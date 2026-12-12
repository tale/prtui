pub mod action;
pub mod command;
mod conversation;
pub mod draft;
pub mod editor;
pub mod effect;
pub mod ex;
pub mod input;
pub mod keymap;
pub mod keys;
pub mod link;
pub mod local;
pub mod mode;
mod navigation;
mod prompt;
pub mod review;
mod scope;
pub mod search;
mod themes;
mod view;

pub use scope::CommitsState;
pub use view::View;

use crate::commits::Pick;
use crate::expand::{self, Gap, Place, Reveal};
use crate::layout::rows::ThreadState;
use crate::layout::{self, Content, Layout};
use crate::overview::{self, FoldState};
use crate::renderer::{Scheme, Schemes, Segment, Theme};
use crate::vim::Cursor;
use action::Action;
use draft::{Anchor, Attachment, Draft, Sync};
use editor::{CommentEditor, Edit};
use effect::{Effect, FilesState, Loading, Message};
use keymap::{Keymap, Resolution};
use link::{Errand, Link};
use mode::{Mode, Selection};
use prtui_core::{
    ChangedFile, Comment, DiffLine, Meta, PullRequest, Review, ReviewThread,
    Summary,
};
use review::{Request, Sent, Submission};
use search::Query;
use std::collections::{HashMap, HashSet};
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;
use termina::event::KeyEvent;

/// Syntax colors for one file: the segments of each of its lines.
pub type Highlight = Vec<Vec<Segment>>;

/// The file under review, gathered from the four places its parts live.
///
/// The patch, conversation, syntax colors, and local drafts arrive
/// independently. Derived per frame so none has to be kept in step.
pub struct OpenFile<'a> {
    pub patch: &'a ChangedFile,
    pub threads: &'a [ReviewThread],
    pub drafts: Vec<&'a Draft>,
    highlight: Option<&'a Highlight>,
}

impl<'a> OpenFile<'a> {
    pub fn line(&self, index: usize) -> Option<&'a DiffLine> {
        self.patch.lines.get(index)
    }

    /// Colors for one line, absent until the background pass reaches the file.
    pub fn segments(&self, index: usize) -> Option<&'a [Segment]> {
        self.highlight?.get(index).map(Vec::as_slice)
    }
}

/// One row of the file tree, with the conversation counts it shows.
pub struct TreeRow<'a> {
    pub file: &'a ChangedFile,
    pub is_selected: bool,
    pub is_viewed: bool,
    pub local: Option<local::LocalFile>,
    pub threads: usize,
    pub unresolved: usize,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Pane {
    Files,
    Diff,
}

/// The top-level views of a pull request, in the order the header lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    Conversation,
    #[default]
    Files,
}

impl Tab {
    pub const ALL: [Self; 2] = [Self::Conversation, Self::Files];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Conversation => "Conversation",
            Self::Files => "Files",
        }
    }
}

/// Where the reader is.
///
/// A conversation the cursor can rest on.
///
/// A thread is named by the id GitHub gave it and a draft by the local id it
/// was filed under, since an unsent one has no other name. Both take the focus,
/// both expand, and both answer to the same keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Card {
    Thread(Arc<str>),
    Draft(u64),
}

impl Card {
    pub fn is_thread(&self, id: &str) -> bool {
        matches!(self, Self::Thread(held) if **held == *id)
    }

    pub const fn is_draft(&self, id: u64) -> bool {
        matches!(self, Self::Draft(held) if *held == id)
    }

    pub const fn draft(&self) -> Option<u64> {
        match self {
            Self::Draft(id) => Some(*id),
            Self::Thread(_) => None,
        }
    }

    pub const fn thread(&self) -> Option<&Arc<str>> {
        match self {
            Self::Thread(id) => Some(id),
            Self::Draft(_) => None,
        }
    }
}

/// Cards folded or unfolded by hand. The rest are open unless settled.
#[derive(Debug, Default)]
pub struct Folds {
    cards: HashMap<Card, bool>,
    details: HashSet<(Arc<str>, usize)>,
}

impl Folds {
    pub fn is_open(&self, card: &Card, is_settled: bool) -> bool {
        self.cards.get(card).copied().unwrap_or(!is_settled)
    }

    /// The `<details>` flipped in one comment.
    pub fn toggled(&self, comment: &str) -> Vec<usize> {
        self.details
            .iter()
            .filter(|(id, _)| &**id == comment)
            .map(|&(_, index)| index)
            .collect()
    }

    fn set(&mut self, card: Card, is_open: bool) {
        self.cards.insert(card, is_open);
    }

    fn reset(&mut self, card: &Card) {
        self.cards.remove(card);
    }

    fn toggle_details(&mut self, comment: Arc<str>, index: usize) {
        let key = (comment, index);
        if !self.details.remove(&key) {
            self.details.insert(key);
        }
    }
}

/// This is what a diff row needs to know that is not a property of the row
/// itself, gathered once so the renderers take a value instead of reaching
/// into the app for whatever they like.
#[derive(Clone, Copy)]
pub struct Focus<'a> {
    pub cursor: usize,
    pub selection: Option<Selection>,
    pub pane: Pane,
    pub card: Option<&'a Card>,
    pub card_line: usize,
    pub folds: &'a Folds,
    pub query: Option<Query<'a>>,
}

impl Focus<'_> {
    /// The diff cursor gives way while a card holds the focus.
    pub fn is_cursor(&self, row: usize) -> bool {
        self.pane == Pane::Diff && self.card.is_none() && row == self.cursor
    }

    pub fn is_selected(&self, row: usize) -> bool {
        self.selection
            .is_some_and(|selection| selection.contains(row))
    }

    pub fn is_thread_focused(&self, id: &str) -> bool {
        self.card_line == 0 && self.card.is_some_and(|card| card.is_thread(id))
    }

    pub fn is_draft_focused(&self, id: u64) -> bool {
        self.card_line == 0 && self.card.is_some_and(|card| card.is_draft(id))
    }

    /// Byte ranges of the active query within one line of the diff.
    pub fn matches(&self, text: &str) -> Vec<Range<usize>> {
        self.query.map_or_else(Vec::new, |query| query.ranges(text))
    }
}

/// Where a composed body will land once it leaves the editor.
pub enum Target {
    /// A span of diff rows. `replacing` names the draft being reopened, so
    /// editing revises it instead of stacking a second comment. It is a draft
    /// id rather than a position: a metadata fetch landing while the composer
    /// is open rebuilds the list, and a position would then name someone else.
    Line {
        anchor: Anchor,
        rows: RangeInclusive<usize>,
        replacing: Option<u64>,
    },
    /// A reply under an existing thread, addressed to its first comment.
    Reply { in_reply_to: Arc<str> },
    /// The whole file. `replacing` names the draft being revised, since a file
    /// takes one remark rather than a stack of them.
    File { replacing: Option<u64> },
}

/// An in-progress comment: the editor buffer plus where it will land.
pub struct Composer {
    pub editor: CommentEditor,
    pub target: Target,
    pub path: Arc<str>,
    /// The body the composer opened on. Escape compares against it rather than
    /// against emptiness, so reopening a draft and changing nothing still
    /// closes on one key.
    original: String,
    /// Set by an escape that had work to lose. The next escape discards; any
    /// other key clears it.
    pub is_discard_armed: bool,
}

impl Composer {
    fn new(editor: CommentEditor, target: Target, path: Arc<str>) -> Self {
        Self {
            original: editor.text(),
            editor,
            target,
            path,
            is_discard_armed: false,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.editor.text() != self.original
    }
}

struct FileFilterSnapshot {
    selected_file: usize,
}

/// Where the diff sat when a search began, so cancelling undoes the incremental
/// preview instead of stranding the cursor on a match the user rejected.
struct SearchOrigin {
    cursor: usize,
    focused_card: Option<Card>,
    diff_scroll: usize,
    overlay: Cursor,
    /// The mode the search was opened from, which is the one accepting or
    /// cancelling returns to. A search started inside a panel has to leave the
    /// reader in that panel.
    mode: Mode,
}

/// What a reveal was asked for, held while the file it needs is on the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wanted {
    /// One run of hidden lines, by index into the open file's gaps.
    Gap(usize, Reveal),
    /// One press on a run: a step off each end it can grow from.
    Step(usize),
    /// Every run at once, which puts the whole file on screen.
    File,
}

/// The runs a reveal asks for, paired with how much of each to open.
///
/// Ordered back to front: a splice moves only what is below it, so working
/// upward leaves every gap still waiting at the index it was found at.
fn wanted_gaps(file: &ChangedFile, wanted: Wanted) -> Vec<(Gap, Reveal)> {
    let gaps = expand::gaps(file);

    match wanted {
        Wanted::Gap(index, reveal) => gaps
            .get(index)
            .map(|gap| (*gap, reveal))
            .into_iter()
            .collect(),
        Wanted::Step(index) => gaps.get(index).map_or_else(Vec::new, |gap| {
            expand::step(gap, expand::STEP)
                .into_iter()
                .map(|reveal| (*gap, reveal))
                .collect()
        }),
        Wanted::File => gaps
            .into_iter()
            .rev()
            .map(|gap| (gap, Reveal::All))
            .collect(),
    }
}

/// Where a pending thread sits in the diff, in the terms a draft is held in.
///
/// A thread whose line no longer exists in the patch — outdated, or against a
/// file the diff does not carry — has no row to mark, so it is dropped rather
/// than drawn in the wrong place.
fn attachment_for(
    thread: &ReviewThread,
    files: &HashMap<&str, &ChangedFile>,
) -> Option<Attachment> {
    if thread.is_file_level {
        return Some(Attachment::File);
    }

    let end_line = thread.anchor_line()?;
    let anchor = Anchor {
        start_line: thread.start_line.unwrap_or(end_line),
        start_side: thread.start_side.unwrap_or(thread.side),
        end_line,
        side: thread.side,
    };

    let file = files.get(&*thread.path)?;
    let rows = draft::rows_for(file, &anchor)?;

    Some(Attachment::Lines { rows, anchor })
}

#[derive(Default)]
struct ReviewState {
    pr: Option<PullRequest>,
    /// Each file is shared independently with the syntax worker. A reveal can
    /// therefore replace or copy only the patch it changes instead of cloning
    /// every changed file to preserve one worker's snapshot.
    files: Vec<Arc<ChangedFile>>,
    threads_by_path: HashMap<Arc<str>, Vec<ReviewThread>>,
    /// The pending review's comments, mirrored locally so they can be drawn
    /// before GitHub has answered for them.
    drafts: Vec<Draft>,
    /// The review the drafts hang off. Absent until the first draft opens one.
    pending_review: Option<Arc<str>>,
    /// Pending threads exactly as GitHub last reported them. Held apart from
    /// the drafts because turning one into a draft needs the file's patch, and
    /// the two arrive independently.
    pending_threads: Vec<ReviewThread>,
    /// Comments discarded here but possibly still in a metadata fetch that left
    /// before the discard landed. Without this they come back from the dead.
    retired: HashSet<Arc<str>>,
    /// Paths GitHub says the reader has already been through, as of the last
    /// metadata fetch. Owned by the server: a toggle is a write that the
    /// refetch behind it reads back.
    viewed: HashSet<Arc<str>>,
    next_draft_id: u64,

    discussion: Vec<Comment>,
    reviews: Vec<Review>,
    summary: SummaryState,
    summary_generation: u64,

    commits: CommitsState,
    commits_generation: u64,
    /// What the diff is showing. Anything but the whole pull request comes
    /// with a scope holding its files.
    pick: Pick,
    scope: Option<scope::Scope>,
    requested: Option<scope::Requested>,
    range_generation: u64,
}

#[derive(Default)]
pub(crate) enum SummaryState {
    #[default]
    Absent,
    Loading,
    Ready(Box<Summary>),
    Failed(String),
}

struct NavigationState {
    mode: Mode,
    selection: Option<Selection>,
    selected_file: usize,
    collapsed: HashSet<Arc<str>>,
    tree_directory: Option<Arc<str>>,
    cursor: usize,
    focused_card: Option<Card>,
    folds: Folds,
    /// 0 is the summary, then one per body row.
    card_line: usize,
    diff_scroll: usize,
    pane: Pane,
    is_files_visible: bool,
    overlay: Cursor,
    overlay_match: Option<usize>,
    overview_folds: FoldState,
    tab: Tab,
    conversation: Cursor,
    /// Conversation entries folded by hand. Threads fold through `folds`.
    conversation_closed: HashSet<Arc<str>>,
    /// The commit a range selection in the commit panel started on.
    commit_anchor: Option<usize>,
    /// The theme in use when the theme list opened, which closing it restores.
    theme_origin: Option<Schemes>,
}

impl Default for NavigationState {
    fn default() -> Self {
        Self {
            mode: Mode::Normal,
            selection: None,
            selected_file: 0,
            collapsed: HashSet::new(),
            tree_directory: None,
            cursor: 0,
            focused_card: None,
            folds: Folds::default(),
            card_line: 0,
            diff_scroll: 0,
            pane: Pane::Files,
            is_files_visible: true,
            overlay: Cursor::default(),
            overlay_match: None,
            overview_folds: FoldState::default(),
            tab: Tab::Files,
            conversation: Cursor::default(),
            conversation_closed: HashSet::new(),
            commit_anchor: None,
            theme_origin: None,
        }
    }
}

#[derive(Default)]
struct PromptState {
    composer: Option<Composer>,
    submission: Option<Submission>,
    /// The review handed to the network, held so a rejection can give the
    /// summary back instead of making the user retype it.
    sending: Option<Submission>,
    file_filter: Option<CommentEditor>,
    search: Option<CommentEditor>,
    command_line: Option<CommentEditor>,
    filter_snapshot: Option<FileFilterSnapshot>,
    search_origin: Option<SearchOrigin>,
    command_history: Vec<String>,
    search_history: Vec<String>,
    filter_history: Vec<String>,
    history_cursor: Option<usize>,
}

#[derive(Default)]
struct RuntimeState {
    status: String,
    loading_frame: usize,
    should_quit: bool,
    picker: themes::Picker,
    in_flight: usize,
    is_refreshing: bool,
    effects: Vec<Effect>,
    loading: Loading,
}

pub struct App {
    local_root: Option<String>,
    local_files: HashMap<Arc<str>, local::LocalFile>,
    review: ReviewState,
    navigation: NavigationState,
    prompts: PromptState,
    runtime: RuntimeState,
    theme: Theme,
    /// The bindings. Configuration the app owns and the view reads, the same
    /// way the theme is.
    keymap: Keymap,
    /// Keyed by path, which is what a file is. A position would only mean
    /// anything for as long as the list it indexes stays put.
    highlights: HashMap<Arc<str>, Highlight>,
    /// The file at head, split into lines, for the paths whose gaps have been
    /// opened. Kept so a second expansion in the same file costs nothing.
    blobs: HashMap<Arc<str>, Arc<[String]>>,
    conversation_cache: layout::conversation::Cache,
    /// Paths whose contents are on the way, so a gap opened while the first is
    /// in flight waits on the same answer rather than asking twice.
    fetching: HashSet<Arc<str>>,
    /// The expansion waiting on a file's contents. One at a time: a gap is
    /// named by where it sits in the patch, and revealing one moves the rest.
    deferred: Option<(Arc<str>, Wanted)>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self::with_theme(Theme::dark())
    }

    pub fn with_theme(theme: Theme) -> Self {
        Self {
            local_root: None,
            local_files: HashMap::new(),
            review: ReviewState::default(),
            navigation: NavigationState::default(),
            prompts: PromptState::default(),
            runtime: RuntimeState::default(),
            theme,
            keymap: Keymap::default(),
            highlights: HashMap::new(),
            blobs: HashMap::new(),
            conversation_cache: layout::conversation::Cache::default(),
            fetching: HashSet::new(),
            deferred: None,
        }
    }

    /// Opens a local snapshot with file navigation and no provider actions.
    pub fn local(
        theme: Theme,
        root: String,
        files: Vec<ChangedFile>,
        blobs: HashMap<Arc<str>, Arc<[String]>>,
        local_files: HashMap<Arc<str>, local::LocalFile>,
    ) -> Self {
        let mut app = Self::with_theme(theme);
        app.local_root = Some(root);
        app.local_files = local_files;
        app.keymap = Keymap::local();
        app.runtime.loading.meta_ready();
        app.set_files(files);
        app.blobs = blobs;
        app.runtime.effects.push(Effect::Highlight);
        app
    }

    pub const fn theme(&self) -> Theme {
        self.theme
    }

    pub const fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// Feeds one key to the bindings. The mode is the keymap's addressing, so
    /// the app supplies it rather than the caller.
    pub fn resolve_key(&mut self, key: KeyEvent) -> Resolution {
        self.keymap.resolve(self.navigation.mode, key)
    }

    /// Drops a half-typed command, which is what a mode change means for one.
    pub fn clear_pending(&mut self) {
        self.keymap.clear();
    }

    pub fn pending_hint(&self) -> String {
        self.keymap.pending_hint()
    }

    pub const fn is_loading(&self) -> bool {
        self.runtime.loading.is_files_pending()
    }

    pub const fn advance_loading(&mut self) {
        self.runtime.loading_frame = self.runtime.loading_frame.wrapping_add(1);
    }

    /// Starts the two independent initial reads exactly once.
    pub fn start(&mut self) {
        if self.local_root.is_some() {
            return;
        }

        let Some(generation) = self.runtime.loading.start() else {
            return;
        };

        self.runtime.effects.reserve(2);
        self.runtime.effects.push(Effect::FetchFiles);
        self.runtime.effects.push(Effect::FetchMeta { generation });
    }

    fn refresh(&mut self) {
        if self.runtime.is_refreshing || self.is_loading() {
            self.runtime.status = "refresh already in progress".into();
            return;
        }
        if self.runtime.in_flight != 0 {
            self.runtime.status =
                "wait for pending requests before refreshing".into();
            return;
        }

        self.runtime.loading.clear_failure();
        self.runtime.is_refreshing = true;
        self.runtime.status = "refreshing…".into();
        self.runtime.effects.push(Effect::FetchFiles);
        if self.local_root.is_some() {
            return;
        }

        if let Some(generation) = self.runtime.loading.request_meta() {
            self.runtime.effects.push(Effect::FetchMeta { generation });
        }
        self.request_summary();
        self.request_commits();
    }

    /// The event loop is the only executor; all policy has already happened by
    /// the time it drains this list.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.runtime.effects)
    }

    fn record_initial_failure(&mut self, failure: String) {
        if self.runtime.loading.fail(failure) {
            self.runtime.effects.push(Effect::ProbeOutage);
        }
    }

    /// Applies one completed effect and queues any follow-up it requires.
    /// Returns whether a visible value changed.
    pub fn receive(&mut self, message: Message) -> bool {
        match message {
            Message::Local {
                files,
                blobs,
                states,
            } => {
                self.local_files = states;
                self.receive(Message::Files(Ok(files)));
                self.blobs = blobs;
                true
            }
            Message::Files(outcome) => {
                let is_refreshing =
                    std::mem::take(&mut self.runtime.is_refreshing);
                let pending_before = self.runtime.loading.pending();

                match outcome {
                    Ok(files) => {
                        let path = self.current_path().map(Arc::<str>::from);
                        self.set_files(files);
                        if is_refreshing {
                            let index = path
                                .and_then(|path| {
                                    self.shown_files()
                                        .iter()
                                        .position(|file| file.path == path)
                                })
                                .unwrap_or(0);
                            self.navigation.selected_file = index;
                            self.set_selected_file(index, false);
                        }
                        if is_refreshing && !self.is_status_alarming() {
                            self.runtime.status = "diff refreshed".into();
                        }
                        self.runtime.effects.push(Effect::Highlight);
                    }
                    Err(error) if is_refreshing => {
                        self.runtime.status =
                            format!("error: refreshing diff: {error}");
                    }
                    Err(error) => {
                        self.fail_files();
                        self.record_initial_failure(error);
                        self.runtime.status = self.runtime.loading.status();
                    }
                }

                if pending_before != 0 && self.runtime.loading.pending() == 0 {
                    self.runtime.status = self.runtime.loading.status();
                }
                true
            }
            Message::Meta {
                generation,
                outcome,
            } => match self.runtime.loading.complete_meta(generation) {
                effect::MetaCompletion::Ignore => false,
                effect::MetaCompletion::Retry(generation) => {
                    self.runtime.effects.push(Effect::FetchMeta { generation });
                    false
                }
                effect::MetaCompletion::Accept => {
                    let pending_before = self.runtime.loading.pending();
                    let is_initial = self.runtime.loading.is_meta_pending();
                    self.runtime.loading.meta_ready();

                    match outcome {
                        Ok(meta) => self.set_meta(*meta),
                        Err(error) if is_initial => {
                            self.record_initial_failure(error);
                        }
                        Err(error) => {
                            self.runtime.status =
                                format!("error: refreshing comments: {error}");
                        }
                    }

                    if pending_before != 0
                        && self.runtime.loading.pending() == 0
                    {
                        self.runtime.status = self.runtime.loading.status();
                    }
                    true
                }
            },
            Message::PartialMeta { generation, meta } => {
                // A refresh holding part of the conversations would hide the
                // rest until it finished, so only the first load takes one.
                if !self.runtime.loading.accepts_partial_meta(generation) {
                    return false;
                }

                self.set_meta(*meta);
                true
            }
            Message::Summary {
                generation,
                outcome,
            } => {
                if generation != self.review.summary_generation {
                    return false;
                }

                self.review.summary = match outcome {
                    Ok(summary) => SummaryState::Ready(summary),
                    Err(error) => SummaryState::Failed(error),
                };
                true
            }
            Message::Commits {
                generation,
                outcome,
            } => self.receive_commits(generation, outcome),
            Message::Range {
                generation,
                outcome,
            } => self.receive_range(generation, outcome),
            Message::Request(outcome) => {
                let sent = outcome.as_ref().ok();
                let needs_refetch = sent.is_some_and(Sent::needs_refetch);
                let is_review = matches!(sent, Some(Sent::Review));
                let invalidates = sent.is_some_and(Sent::invalidates_fetch);
                if outcome.is_err() {
                    self.runtime.should_quit = false;
                }
                self.finish(outcome);
                if is_review {
                    self.request_summary();
                    self.request_commits();
                }

                if invalidates {
                    self.runtime.loading.invalidate_meta();
                }
                if needs_refetch
                    && let Some(generation) =
                        self.runtime.loading.request_meta()
                {
                    self.runtime.effects.push(Effect::FetchMeta { generation });
                }
                true
            }
            Message::Outage(summary) => {
                self.runtime.loading.set_outage(summary);
                self.runtime.status = self.runtime.loading.status();
                true
            }
            Message::ExternalFailure(error) => {
                self.runtime.status = format!("error: {error}");
                true
            }
        }
    }

    pub const fn should_quit(&self) -> bool {
        self.runtime.should_quit && self.runtime.in_flight == 0
    }

    pub const fn take_failure(&mut self) -> Option<String> {
        self.runtime.loading.take_failure()
    }

    /// File patches are the only data required to make the main review surface
    /// useful. PR metadata and review threads may arrive independently later.
    pub fn set_files<I>(&mut self, files: I)
    where
        I: IntoIterator,
        I::Item: Into<Arc<ChangedFile>>,
    {
        self.highlights.clear();
        self.blobs.clear();
        self.deferred = None;
        self.review.files = files.into_iter().map(Into::into).collect();
        self.runtime.loading.files = FilesState::Loaded;
        self.reseed_drafts();
    }

    /// A failed diff still leaves the independently loaded metadata visible.
    pub fn fail_files(&mut self) {
        self.review.files.clear();
        self.runtime.loading.files = FilesState::Failed;
    }

    /// Whether the status bar should paint its text as a failure.
    pub fn is_status_alarming(&self) -> bool {
        self.runtime.status.starts_with("error:")
            || self.runtime.status.starts_with("outage:")
    }

    pub const fn files_placeholder(&self) -> &'static str {
        match self.runtime.loading.files {
            FilesState::Failed => "diff unavailable",
            _ => "no changed files",
        }
    }

    /// Swap the complete renderer palette and discard syntax colors produced
    /// under the previous one.
    pub fn set_theme(&mut self, theme: Theme) -> bool {
        if self.theme == theme {
            return false;
        }

        self.theme = theme;
        self.highlights.clear();
        self.runtime.effects.push(Effect::Highlight);
        true
    }

    /// Files the threads by path, which is the only way anything looks one up.
    /// They move rather than copy: a review's whole comment history is the
    /// heaviest thing the app holds and one owner is enough.
    ///
    /// A pending thread is this session's own unsubmitted work, so it becomes a
    /// draft instead of a conversation on the diff.
    pub fn set_meta(&mut self, meta: Meta) {
        let mut by_path: HashMap<Arc<str>, Vec<ReviewThread>> = HashMap::new();
        let mut pending = Vec::new();

        for thread in meta.threads {
            if !thread.is_pending() {
                by_path.entry(thread.path.clone()).or_default().push(thread);
                continue;
            }

            // A discard that GitHub has already answered can still be missing
            // from a fetch that left before it, so the thread is dropped rather
            // than drawn back onto the diff.
            if !self.is_retired(&thread) {
                pending.push(thread);
            }
        }

        self.review.retired.retain(|id| {
            pending.iter().any(|thread| thread.comments[0].id == *id)
        });

        self.review.threads_by_path = by_path;
        self.review.pending_threads = pending;
        self.review.viewed = meta.viewed;
        self.review.pending_review = meta.pending_review;
        self.review.discussion = meta.discussion;
        self.review.reviews = meta.reviews;
        self.review.pr = Some(meta.pr);
        self.reseed_drafts();
        self.create_drafts();
    }

    fn is_retired(&self, thread: &ReviewThread) -> bool {
        thread
            .comments
            .first()
            .is_some_and(|first| self.review.retired.contains(&first.id))
    }

    /// Rebuilds the drafts from what GitHub last reported.
    ///
    /// A draft the server has not caught up with yet outranks its own stale
    /// copy: the screen is the newer of the two until the write lands, and
    /// dropping the local one would undo an edit in front of the user.
    ///
    /// A comment GitHub has already named keeps the local id it was drawn
    /// under. That id is what the focus and a reopened composer address, and a
    /// refetch lands after every write, so minting a new one each time would
    /// pull the cursor off the card under it.
    fn reseed_drafts(&mut self) {
        let known: HashMap<Arc<str>, u64> = self
            .review
            .drafts
            .iter()
            .filter_map(|draft| Some((draft.remote.clone()?, draft.id)))
            .collect();

        let files: HashMap<&str, &ChangedFile> = self
            .review
            .files
            .iter()
            .map(|file| (&*file.path, &**file))
            .collect();

        let mut seeded: Vec<Draft> = Vec::new();
        for thread in &self.review.pending_threads {
            let Some(comment) = thread.comments.first() else {
                continue;
            };
            let Some(attachment) = attachment_for(thread, &files) else {
                continue;
            };

            seeded.push(Draft {
                id: 0,
                path: thread.path.clone(),
                attachment,
                body: comment.body.clone(),
                remote: Some(comment.id.clone()),
                sync: Sync::Synced,
            });
        }

        let mut in_flight: Vec<Draft> = std::mem::take(&mut self.review.drafts)
            .into_iter()
            .filter(|draft| !draft.sync.is_settled())
            .collect();

        seeded.retain(|seed| {
            !in_flight.iter().any(|draft| draft.remote == seed.remote)
        });
        for draft in &mut seeded {
            draft.id = draft
                .remote
                .as_ref()
                .and_then(|comment| known.get(comment).copied())
                .unwrap_or_else(|| self.take_draft_id());
        }

        seeded.append(&mut in_flight);
        self.review.drafts = seeded;
        self.prune_focus();
    }

    /// Drops a focus naming a draft that is no longer held. A card the cursor
    /// rests on takes the cursor with it, so one that stopped existing would
    /// leave nothing on screen marked at all.
    fn prune_focus(&mut self) {
        let Some(id) =
            self.navigation.focused_card.as_ref().and_then(Card::draft)
        else {
            return;
        };

        if self.draft_by_id(id).is_none() {
            self.set_focus(None);
        }
    }

    const fn take_draft_id(&mut self) -> u64 {
        self.review.next_draft_id += 1;
        self.review.next_draft_id
    }

    pub fn current_file(&self) -> Option<&ChangedFile> {
        self.shown_files()
            .get(self.navigation.selected_file)
            .map(AsRef::as_ref)
    }

    pub fn current_path(&self) -> Option<&str> {
        self.current_file().map(|file| &*file.path)
    }

    pub const fn collapsed(&self) -> &HashSet<Arc<str>> {
        &self.navigation.collapsed
    }

    pub fn tree_directory(&self) -> Option<&str> {
        self.navigation.tree_directory.as_deref()
    }

    pub fn tree_row(&self, index: usize) -> Option<TreeRow<'_>> {
        let file = self.shown_files().get(index)?;
        let threads = self
            .shown_threads()
            .get(&file.path)
            .map_or(&[][..], Vec::as_slice);

        Some(TreeRow {
            file,
            is_selected: index == self.navigation.selected_file,
            is_viewed: self.review.viewed.contains(&file.path),
            local: self.local_files.get(&file.path).copied(),
            threads: threads.len(),
            unresolved: threads
                .iter()
                .filter(|thread| !ThreadState::of(thread).is_settled())
                .count(),
        })
    }

    pub fn focus(&self) -> Focus<'_> {
        Focus {
            cursor: self.navigation.cursor,
            selection: self.navigation.selection,
            pane: self.navigation.pane,
            card: self.navigation.focused_card.as_ref(),
            card_line: self.navigation.card_line,
            folds: &self.navigation.folds,
            query: self.live_query(),
        }
    }

    pub fn open(&self) -> Option<OpenFile<'_>> {
        let patch = self.current_file()?;

        Some(OpenFile {
            patch,
            threads: self
                .shown_threads()
                .get(&patch.path)
                .map_or(&[], Vec::as_slice),
            drafts: if self.review.scope.is_some() {
                Vec::new()
            } else {
                self.drafts_for(&patch.path)
            },
            highlight: self.highlights.get(&patch.path),
        })
    }

    pub fn diff_len(&self) -> usize {
        self.current_file().map_or(0, |f| f.lines.len())
    }

    /// Files still waiting for colors, the open one first.
    pub fn uncolored(&self) -> Vec<Arc<ChangedFile>> {
        let mut files: Vec<_> = self
            .shown_files()
            .iter()
            .filter(|file| !self.highlights.contains_key(&file.path))
            .cloned()
            .collect();

        let open = files
            .iter()
            .position(|file| Some(&*file.path) == self.current_path());
        if let Some(open) = open {
            files[..=open].rotate_right(1);
        }

        files
    }

    /// Keeps colors made for the patch and scheme on screen now, and says
    /// whether they belong to the open file.
    pub fn set_highlight(
        &mut self,
        file: &Arc<ChangedFile>,
        scheme: Scheme,
        styled: Highlight,
    ) -> bool {
        let is_shown = self
            .shown_files()
            .iter()
            .any(|shown| Arc::ptr_eq(shown, file));
        if !is_shown || scheme != self.theme.syntax {
            return false;
        }

        self.highlights.insert(file.path.clone(), styled);
        self.current_path() == Some(&*file.path)
    }

    /// The runs of the open file its patch left out, in the order they read.
    ///
    /// The trailing run ends wherever the file ends, which the patch cannot
    /// say. Once the file itself is in hand that run can name a real count, or
    /// go away when the patch already reached the end.
    pub fn gaps(&self) -> Vec<Gap> {
        let Some(file) = self.current_file() else {
            return Vec::new();
        };

        let mut gaps = expand::gaps(file);
        let Some(content) = self.blobs.get(&file.path) else {
            return gaps;
        };

        if let Some(last) = gaps.last_mut()
            && last.place == Place::Trailing
        {
            last.len = Some(last.len_in(content.len()));
        }
        gaps.retain(|gap| gap.len != Some(0));

        gaps
    }

    /// The run of hidden lines the cursor is addressing.
    ///
    /// A gap is drawn on the hunk header below it, so that header is what the
    /// cursor rests on to name one. The trailing gap has no header of its own,
    /// so the last line of the patch stands in for it.
    fn gap_at_cursor(&self) -> Option<usize> {
        let last = self.current_file()?.lines.len().checked_sub(1)?;
        let cursor = self.navigation.cursor;

        self.gaps().into_iter().position(|gap| match gap.place {
            Place::Trailing => cursor == last,
            Place::Leading | Place::Between => gap.at == cursor,
        })
    }

    /// Pulls part of the run under the cursor into the diff.
    pub fn expand(&mut self, reveal: Reveal) {
        let Some(gap) = self.gap_at_cursor() else {
            self.runtime.status = "no hidden lines here".into();
            return;
        };

        self.open_gaps(Wanted::Gap(gap, reveal));
    }

    /// Grows the run under the cursor from each end.
    pub(super) fn expand_step(&mut self) {
        let Some(gap) = self.gap_at_cursor() else {
            return;
        };

        self.open_gaps(Wanted::Step(gap));
    }

    pub(super) fn is_on_gap(&self) -> bool {
        self.gap_at_cursor().is_some()
    }

    /// Pulls in every run the open file's patch left out, which is the whole
    /// file rather than the parts of it that changed.
    pub fn expand_file(&mut self) {
        self.open_gaps(Wanted::File);
    }

    /// The file's contents are fetched the first time a gap in it is opened,
    /// and the reveal is replayed once they land; after that every further gap
    /// in the same file opens with no round trip.
    fn open_gaps(&mut self, wanted: Wanted) {
        let Some(file) = self.current_file() else {
            return;
        };
        let path = file.path.clone();

        // A deleted file is not at head to be read, and the patch already
        // carries every line it had.
        if file.status == "removed" {
            self.runtime.status = "no file at head to expand".into();
            return;
        }

        if let Some(content) = self.blobs.get(&path).cloned() {
            self.runtime.status = self.reveal(&path, wanted, &content);
            return;
        }

        if self.local_root.is_some() {
            self.runtime.status = "file contents unavailable".into();
            return;
        }

        // The commit to read the file at comes with the metadata, which is a
        // separate fetch and may not have landed yet.
        let Some(commit) = self.head_commit() else {
            self.runtime.status = "still loading the pull request".into();
            return;
        };

        self.deferred = Some((path.clone(), wanted));
        if self.fetching.insert(path.clone()) {
            self.send(Request::Blob { path, commit });
            self.runtime.status = "loading the file…".into();
        }
    }

    /// What the cursor is on, addressed on the web.
    ///
    /// A conversation names itself, code names the file at the head commit,
    /// and anything else names the pull request. The commit is what makes it a
    /// permalink: a branch moves out from under one.
    fn permalink(&self, layout: &Layout) -> Link {
        if let Some(link) = self.comment_link(layout) {
            return link;
        }

        self.code_link().unwrap_or(Link::PullRequest)
    }

    fn comment_link(&self, layout: &Layout) -> Option<Link> {
        let card = self.navigation.focused_card.as_ref()?;
        let comments = &self.thread(card.thread()?)?.comments;
        let index = layout
            .rows
            .comment_at(card, self.navigation.card_line)
            .unwrap_or(0);

        comments.get(index)?.reply_target.clone().map(Link::Comment)
    }

    fn code_link(&self) -> Option<Link> {
        let commit = self.head_commit()?;
        let file = self.current_file()?;

        // A file the change deletes is not at head to be linked to.
        if file.status == "removed" {
            return None;
        }

        let lines = match self.navigation.pane {
            Pane::Files => None,
            Pane::Diff => self.cursor_lines(),
        };

        Some(Link::Blob {
            commit,
            path: Arc::clone(&file.path),
            lines,
        })
    }

    /// The new-side numbers the cursor or the selection covers. A span with
    /// nothing on the new side is a run of deletions, which has no line at
    /// head to name, so the link falls back to the file itself.
    fn cursor_lines(&self) -> Option<(u32, u32)> {
        let rows = self.navigation.selection.map_or(
            self.navigation.cursor..=self.navigation.cursor,
            |selection| selection.range(),
        );
        let lines = self.current_file()?.lines.get(rows)?;
        let numbers: Vec<u32> =
            lines.iter().filter_map(|line| line.new_line).collect();

        Some((*numbers.iter().min()?, *numbers.iter().max()?))
    }

    /// The comment under the cursor, or else the pull request. Never a blob
    /// page, which drops the reader out of the review.
    fn open_link(&mut self, layout: &Layout) {
        let link = self.comment_link(layout);
        self.runtime.status = if link.is_some() {
            "opening the comment".into()
        } else {
            "opening the pull request".into()
        };
        self.runtime.effects.push(Effect::Errand(Errand::Open(
            link.unwrap_or(Link::PullRequest),
        )));
    }

    fn yank_link(&mut self, layout: &Layout) {
        let link = self.permalink(layout);
        self.runtime.status = "yanked link".into();
        self.runtime
            .effects
            .push(Effect::Errand(Errand::Copy(link)));

        if self.navigation.mode == Mode::Visual {
            self.navigation.mode = Mode::Normal;
            self.navigation.selection = None;
        }
    }

    fn yank_pull_request(&mut self) {
        self.runtime.status = "yanked pull request link".into();
        self.runtime
            .effects
            .push(Effect::Errand(Errand::Copy(Link::PullRequest)));
    }

    fn blob_loaded(
        &mut self,
        path: &Arc<str>,
        commit: &Arc<str>,
        lines: &Arc<[String]>,
    ) -> String {
        self.fetching.remove(path);

        // Read for a pick the reader has since moved off.
        if self.head_commit().as_ref() != Some(commit) {
            return String::new();
        }

        self.blobs.insert(path.clone(), lines.clone());

        match self.deferred.take() {
            Some((waiting, wanted)) if waiting == *path => {
                self.reveal(path, wanted, lines)
            }
            deferred => {
                self.deferred = deferred;
                String::new()
            }
        }
    }

    /// Splices a run of the file into the open patch and puts everything
    /// addressed by line back where it now belongs.
    fn reveal(
        &mut self,
        path: &Arc<str>,
        wanted: Wanted,
        content: &[String],
    ) -> String {
        let Some(index) = self
            .shown_files()
            .iter()
            .position(|file| file.path == *path)
        else {
            return String::new();
        };

        // The worker owns an Arc to this file while it colors it. Copy-on-write
        // preserves that snapshot when necessary, but never touches any other
        // file in the review.
        let file = Arc::make_mut(&mut self.review.shown_files_mut()[index]);
        let mut count = 0;

        // Each splice moves only what is below it, so the cursor follows one
        // gap at a time rather than the whole expansion at once.
        for (gap, how) in wanted_gaps(file, wanted) {
            let before = file.lines.len();
            let Some(revealed) = expand::reveal(file, &gap, how, content)
            else {
                continue;
            };

            count += revealed.count;
            if revealed.at > self.navigation.cursor {
                continue;
            }

            let shift = file.lines.len().cast_signed() - before.cast_signed();
            self.navigation.cursor =
                self.navigation.cursor.saturating_add_signed(shift);
            self.navigation.diff_scroll =
                self.navigation.diff_scroll.saturating_add_signed(shift);
        }

        if count == 0 {
            return "nothing left to expand".into();
        }

        // Colors are held per line and drafts are anchored by line number, so
        // both are stale from the reveal downward.
        self.highlights.remove(path);
        self.runtime.effects.push(Effect::Highlight);
        self.reanchor_drafts();

        format!("expanded {count} lines")
    }

    /// Recomputes the rows each draft covers. A draft names its lines by
    /// number, so a reveal leaves the rows it was drawn on pointing elsewhere.
    fn reanchor_drafts(&mut self) {
        let files = &self.review.files;

        for draft in &mut self.review.drafts {
            let Some(anchor) = draft.anchor().copied() else {
                continue;
            };
            let Some(file) = files.iter().find(|file| file.path == draft.path)
            else {
                continue;
            };
            let Some(rows) = draft::rows_for(file, &anchor) else {
                continue;
            };

            draft.attachment = Attachment::Lines { rows, anchor };
        }
    }

    pub fn apply(&mut self, action: &Action, layout: &Layout) {
        if self.local_root.is_some() && !action.is_local() {
            self.runtime.status =
                "command unavailable for local changes".into();
            return;
        }

        // Only a second escape discards, so every other key stands the composer
        // back down.
        if self.review.scope.is_some() && action.is_review_write() {
            self.runtime.status =
                "read-only here: pick all changes (L) to comment".into();
            return;
        }

        if !matches!(action, Action::CancelComment)
            && let Some(composer) = self.prompts.composer.as_mut()
        {
            composer.is_discard_armed = false;
        }
        if !matches!(action, Action::CancelSubmit)
            && let Some(submission) = self.prompts.submission.as_mut()
        {
            submission.is_discard_armed = false;
        }

        if self.navigation.tab == Tab::Conversation
            && self.navigation.mode == Mode::Normal
            && self.apply_on_conversation(action, layout)
        {
            return;
        }

        let is_commits = self.navigation.mode == Mode::Commits;
        match *action {
            Action::Activate if is_commits => self.activate_commit(layout),
            Action::EnterVisual if is_commits => {
                self.toggle_commit_span(layout);
            }
            Action::CloseOverlay if self.navigation.commit_anchor.is_some() => {
                self.navigation.commit_anchor = None;
            }
            Action::OpenCommits => self.open_commits(layout),
            Action::Refresh => self.refresh(),
            Action::Quit => {
                self.runtime.should_quit = true;
                if self.runtime.in_flight != 0 {
                    self.runtime.status =
                        "waiting for pending requests before leaving…".into();
                }
            }
            // The cursor starts on the theme in use, or on `auto` when that is
            // a pair the list lacks, so there is nothing to preview yet.
            Action::OpenThemes => return self.open_themes(layout),
            Action::SetTheme(schemes) => {
                let background = self.theme.terminal_background;
                self.set_theme(Theme::new(schemes, background));
            }
            Action::PickTheme => self.pick_theme(),
            Action::CloseOverlay if self.navigation.mode == Mode::Themes => {
                self.cancel_themes();
            }
            Action::TogglePane => self.toggle_pane(),
            Action::ToggleTree => {
                self.navigation.is_files_visible =
                    !self.navigation.is_files_visible;
                if self.navigation.is_files_visible {
                    self.navigation.pane = Pane::Files;
                } else {
                    self.navigation.pane = Pane::Diff;
                }
            }
            Action::Activate | Action::Expand(_)
                if self.navigation.mode.is_overlay() =>
            {
                self.toggle_overview_fold(layout);
            }
            Action::Activate => self.activate(layout),
            Action::ToggleFold => self.toggle_fold(layout),
            Action::OpenFold => self.fold_focused(true, layout),
            Action::CloseFold => self.fold_focused(false, layout),
            Action::OpenAllFolds => self.fold_all(true, layout),
            Action::CloseAllFolds => self.fold_all(false, layout),
            Action::LeaveThread => self.set_focus(None),
            Action::OpenTab(tab) => self.open_tab(tab),
            Action::NextTab(None) => self.step_tab(1, false),
            Action::NextTab(Some(position)) => {
                if let Some(&tab) = Tab::ALL.get(position.wrapping_sub(1)) {
                    self.open_tab(tab);
                }
            }
            Action::PrevTab(count) => self.step_tab(count, true),
            Action::FocusFiles => self.focus_files(),
            Action::FocusDiff => self.focus_diff(),
            Action::StartFind => self.start_find(),
            Action::ClearFind => self.clear_find(),
            Action::Escape => self.escape(),
            Action::AcceptFileFilter => self.accept_file_filter(),
            Action::CancelFileFilter => self.cancel_file_filter(),
            Action::AcceptSearch => self.accept_search(layout),
            Action::CancelSearch => self.cancel_search(),
            Action::NextMatch(count) => self.jump_match(1, count, layout),
            Action::PrevMatch(count) => self.jump_match(-1, count, layout),
            Action::NextFile(count) => self.step_file(1, count, layout),
            Action::PrevFile(count) => self.step_file(-1, count, layout),
            Action::NextComment(count, threads) => {
                self.jump_comment(1, count, threads, layout);
            }
            Action::PrevComment(count, threads) => {
                self.jump_comment(-1, count, threads, layout);
            }
            Action::Move(motion) => self.travel(motion, layout),

            Action::EnterVisual => {
                if self.navigation.pane == Pane::Diff {
                    self.set_focus(None);
                    self.navigation.mode = Mode::Visual;
                    self.navigation.selection =
                        Some(Selection::at(self.navigation.cursor));
                }
            }
            Action::LeaveVisual => {
                self.navigation.mode = Mode::Normal;
                self.navigation.selection = None;
            }

            Action::StartComment => self.start_comment(layout),
            Action::StartFileComment => self.start_file_comment(layout),
            Action::CommitComment => self.commit_comment(),
            Action::CancelComment => self.cancel_comment(),
            Action::EditDraft => self.edit_draft(layout),
            Action::DeleteDraft => self.delete_draft(),
            Action::ToggleResolved => self.toggle_resolved(),
            Action::ToggleViewed => self.toggle_viewed(layout),
            Action::Expand(reveal) => self.expand(reveal),
            Action::ExpandFile => self.expand_file(),

            Action::StartSubmit => self.start_submit(layout),
            Action::CommitSubmit => self.commit_submit(),
            Action::CancelSubmit => self.cancel_submit(),
            Action::CycleEvent(direction) => {
                if let Some(submission) = self.prompts.submission.as_mut() {
                    submission.event = submission.event.step(direction);
                }
            }

            Action::OpenHelp => {
                self.navigation.mode = Mode::Help;
                self.navigation.overlay = Cursor::default();
            }
            Action::OpenOverview => {
                self.navigation.mode = Mode::Overview;
                self.navigation.overlay = Cursor::default();
                self.navigation.overview_folds = FoldState::default();
                self.request_summary();
            }
            Action::CloseOverlay => {
                self.navigation.mode = Mode::Normal;
                self.navigation.overlay = Cursor::default();
                self.navigation.overlay_match = None;
            }
            Action::OpenInBrowser => self.open_link(layout),
            Action::YankLink => self.yank_link(layout),
            Action::YankPullRequest => self.yank_pull_request(),
            Action::StartCommandLine => self.start_command_line(),
            Action::RunCommandLine => self.run_command_line(layout),
            Action::CancelCommandLine => self.cancel_command_line(),
            Action::WalkHistory(direction) => {
                self.walk_history(direction, layout);
            }
            Action::EditLine(edit) => self.edit_line(edit, layout),
        }

        self.preview_theme();
    }

    fn request_summary(&mut self) {
        self.review.summary_generation =
            self.review.summary_generation.wrapping_add(1);
        let generation = self.review.summary_generation;

        self.review.summary = SummaryState::Loading;
        self.runtime
            .effects
            .push(Effect::FetchSummary { generation });
    }

    fn toggle_overview_fold(&mut self, layout: &Layout) {
        if self.navigation.mode != Mode::Overview {
            return;
        }

        let Some(Content::Overview(rows)) =
            layout.overlay.as_ref().map(|overlay| &overlay.content)
        else {
            return;
        };
        let Some(fold) = rows.fold_at(self.navigation.overlay.index).cloned()
        else {
            return;
        };

        self.navigation.overview_folds.toggle(&fold);

        let SummaryState::Ready(summary) = &self.review.summary else {
            return;
        };
        let width = layout
            .overlay
            .as_ref()
            .map_or(0, |overlay| overlay.inner.width as usize);
        let body = self.review.pr.as_ref().map_or("", |pr| pr.body.as_str());
        let len = overview::build(
            summary,
            body,
            &self.review.discussion,
            &self.review.reviews,
            &self.navigation.overview_folds,
            width,
            self.theme,
        )
        .len();
        self.navigation.overlay.jump(
            self.navigation.overlay.index,
            len,
            layout.overlay_viewport(),
        );
    }

    /// Borrows the immutable state consumed by layout and rendering.
    pub fn view(&self) -> View<'_> {
        View::new(self)
    }
}
