//! The conversation tab: the description, then everything said about the
//! pull request, newest first.

use super::rows::{self, BORDER, ThreadState, card_span, thread_rows};
use crate::app::{Card, Folds};
use crate::renderer::Theme;
use crate::renderer::markdown::{self, Block as MarkdownBlock};
use crate::summary;
use crate::text::measure::{text_width, truncate};
use prtui_core::{Comment, PullRequest, Review, ReviewThread, Verdict};
use ratatui::style::{Color, Modifier};
use ratatui::text::Span;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::discriminant;
use std::sync::{Arc, Mutex, PoisonError};

/// Columns left blank on each side of a card.
pub const MARGIN: usize = 1;

/// How far a review's threads sit in from the review.
const NEST: usize = 2;

/// What a run of rows on the tab belongs to, by provider id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Description(Arc<str>),
    Comment(Arc<str>),
    Review(Arc<str>),
    Thread(Arc<str>),
}

impl Entry {
    pub const fn id(&self) -> &Arc<str> {
        match self {
            Self::Description(id)
            | Self::Comment(id)
            | Self::Review(id)
            | Self::Thread(id) => id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub spans: Vec<Span<'static>>,
    /// The card's border. A row without one is the gap between two cards.
    pub border: Option<Color>,
    pub entry: Option<usize>,
    /// Which of a thread's comments the row belongs to.
    pub comment: Option<usize>,
    /// The `<details>` this row is the summary of, by comment id and index.
    pub details: Option<(Arc<str>, usize)>,
    /// Columns the card sits in by, beyond the margin.
    pub indent: usize,
}

#[derive(Debug, Default)]
pub struct Rows {
    all: Vec<Row>,
    entries: Vec<Entry>,
    starts: Vec<usize>,
}

impl Rows {
    pub const fn len(&self) -> usize {
        self.all.len()
    }

    pub const fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn get(&self, row: usize) -> Option<&Row> {
        self.all.get(row)
    }

    pub fn window(&self, start: usize, height: usize) -> &[Row] {
        let start = start.min(self.all.len());
        let end = start.saturating_add(height).min(self.all.len());
        &self.all[start..end]
    }

    /// Which entry `row` is in, counting from 1. A gap counts with the entry
    /// above it.
    pub fn entry_position(&self, row: usize) -> usize {
        self.starts.iter().filter(|&&start| start <= row).count()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn entry_at(&self, row: usize) -> Option<&Entry> {
        self.entries.get(self.all.get(row)?.entry?)
    }

    /// The first row of the entry `count` entries away from the one `row` is
    /// in. Stepping back from inside an entry lands on its own first row.
    pub fn step_entry(
        &self,
        row: usize,
        direction: isize,
        count: usize,
    ) -> usize {
        let Some(&last) = self.starts.last() else {
            return row;
        };

        let mut row = row;
        for _ in 0..count.max(1) {
            row = if direction > 0 {
                self.starts
                    .iter()
                    .copied()
                    .find(|&start| start > row)
                    .unwrap_or(last)
            } else {
                self.starts
                    .iter()
                    .copied()
                    .rev()
                    .find(|&start| start < row)
                    .unwrap_or(0)
            };
        }
        row
    }
}

pub struct View<'a> {
    pub pr: &'a PullRequest,
    pub discussion: &'a [Comment],
    pub reviews: &'a [Review],
    pub threads: Vec<&'a ReviewThread>,
    /// Entries folded by hand. Threads fold through `folds`, shared with the
    /// diff.
    pub closed: &'a HashSet<Arc<str>>,
    pub folds: &'a Folds,
    pub width: usize,
    pub theme: Theme,
}

enum Item<'a> {
    Comment(&'a Comment),
    Review(&'a Review),
    Thread(&'a ReviewThread),
}

impl Item<'_> {
    fn id(&self) -> &str {
        match self {
            Self::Comment(comment) => &comment.id,
            Self::Review(review) => &review.id,
            Self::Thread(thread) => &thread.id,
        }
    }

    fn at(&self) -> &str {
        match self {
            Self::Comment(comment) => &comment.created_at,
            Self::Review(review) => &review.submitted_at,
            Self::Thread(thread) => thread
                .comments
                .first()
                .map_or("", |comment| comment.created_at.as_str()),
        }
    }
}

/// The last conversation built. A long pull request takes long enough to lay out that
/// doing it on every frame makes each key lag, so it is reused for as long as
/// nothing it was built from has changed.
#[derive(Default)]
pub struct Cache(Mutex<Option<(u64, Theme, Arc<Rows>)>>);

impl Cache {
    pub fn get_or_build(&self, view: &View<'_>) -> Arc<Rows> {
        let key = fingerprint(view);
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((built, theme, rows)) = slot.as_ref()
            && *built == key
            && *theme == view.theme
        {
            return Arc::clone(rows);
        }

        let rows = Arc::new(build(view));
        *slot = Some((key, view.theme, Arc::clone(&rows)));
        rows
    }
}

// Everything `build` reads apart from the theme, which is compared whole. A
// field read there and left out here would leave the tab showing stale text.
fn fingerprint(view: &View<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    let folds = view.folds;
    let entry = |id: &Arc<str>, hasher: &mut DefaultHasher| {
        id.hash(hasher);
        view.closed.contains(id).hash(hasher);
        folds.toggled(id).hash(hasher);
    };

    view.width.hash(&mut hasher);

    let pr = view.pr;
    entry(&pr.id, &mut hasher);
    (&pr.author, &pr.created_at, &pr.body).hash(&mut hasher);

    for comment in view.discussion {
        entry(&comment.id, &mut hasher);
        (&comment.author, &comment.created_at, &comment.body).hash(&mut hasher);
    }

    for review in view.reviews {
        entry(&review.id, &mut hasher);
        discriminant(&review.verdict).hash(&mut hasher);
        (&review.author, &review.submitted_at, &review.body).hash(&mut hasher);
    }

    for thread in &view.threads {
        let is_settled = ThreadState::of(thread).is_settled();
        (&thread.id, &thread.path, thread.line, thread.original_line)
            .hash(&mut hasher);
        (thread.is_file_level, thread.is_resolved, thread.is_outdated)
            .hash(&mut hasher);
        review_of(thread).hash(&mut hasher);
        folds
            .is_open(&Card::Thread(thread.id.clone()), is_settled)
            .hash(&mut hasher);

        thread.comments.len().hash(&mut hasher);
        for comment in &thread.comments {
            entry(&comment.id, &mut hasher);
            (&comment.author, &comment.created_at, &comment.body)
                .hash(&mut hasher);
        }
    }

    hasher.finish()
}

pub fn build(view: &View<'_>) -> Rows {
    let mut builder = Builder {
        view,
        rows: Rows::default(),
        body_width: view.width.saturating_sub(2 * MARGIN + BORDER),
        indent: 0,
        nested: HashMap::new(),
    };

    builder.description();

    // A thread hangs under the review that started it. One whose review is
    // not listed, such as a draft, stands on its own.
    let mut standalone = Vec::new();
    for &thread in &view.threads {
        match review_of(thread)
            .filter(|id| view.reviews.iter().any(|review| &review.id == *id))
        {
            Some(id) => builder.nested.entry(id).or_default().push(thread),
            None => standalone.push(thread),
        }
    }
    for threads in builder.nested.values_mut() {
        threads.sort_by(|a, b| {
            (&a.path, a.line.or(a.original_line), &a.id).cmp(&(
                &b.path,
                b.line.or(b.original_line),
                &b.id,
            ))
        });
    }

    let mut items: Vec<Item<'_>> = view
        .discussion
        .iter()
        .map(Item::Comment)
        .chain(view.reviews.iter().map(Item::Review))
        .chain(standalone.into_iter().map(Item::Thread))
        .collect();

    // Newest first. Something not yet dated has not happened yet, so it is
    // newer than everything. Ties fall back to the id so a refetch cannot
    // reshuffle them.
    items.sort_by(|a, b| {
        (!a.at().is_empty(), Reverse(a.at()), a.id()).cmp(&(
            !b.at().is_empty(),
            Reverse(b.at()),
            b.id(),
        ))
    });

    for item in items {
        match item {
            Item::Comment(comment) => builder.comment(comment),
            Item::Review(review) => builder.review(review),
            Item::Thread(thread) => builder.thread(thread),
        }
    }

    builder.rows
}

fn review_of(thread: &ReviewThread) -> Option<&Arc<str>> {
    thread.comments.first()?.review.as_ref()
}

struct Builder<'a, 'b> {
    view: &'b View<'a>,
    rows: Rows,
    body_width: usize,
    /// Rows pushed now sit in by this much.
    indent: usize,
    /// Each review's threads, by review id.
    nested: HashMap<&'a Arc<str>, Vec<&'a ReviewThread>>,
}

impl Builder<'_, '_> {
    fn description(&mut self) {
        let pr = self.view.pr;
        let theme = self.view.theme;
        let entry = Entry::Description(Arc::clone(&pr.id));
        let is_open = self.is_open(&entry);

        let header = self.header(
            marker(is_open),
            &pr.author,
            vec![card_span(
                "opened this",
                theme.muted,
                Modifier::empty(),
                theme,
            )],
            &pr.created_at,
        );
        self.push_entry(entry, theme.accent, header, None);

        if !is_open {
            return;
        }
        if pr.body.trim().is_empty() {
            let empty = card_span(
                "no description",
                theme.dim,
                Modifier::empty(),
                theme,
            );
            self.push_row(vec![empty], theme.accent);
            return;
        }
        self.push_markdown(&pr.id, &pr.body, theme.accent);
    }

    fn comment(&mut self, comment: &Comment) {
        let theme = self.view.theme;
        let entry = Entry::Comment(Arc::clone(&comment.id));
        let is_open = self.is_open(&entry);

        let header = self.header(
            marker(is_open),
            &comment.author,
            vec![card_span(
                "commented",
                theme.muted,
                Modifier::empty(),
                theme,
            )],
            &comment.created_at,
        );
        self.push_entry(entry, theme.accent, header, None);

        if is_open {
            self.push_markdown(&comment.id, &comment.body, theme.accent);
        }
    }

    fn review(&mut self, review: &Review) {
        let theme = self.view.theme;
        let entry = Entry::Review(Arc::clone(&review.id));
        let has_body = !review.body.trim().is_empty();
        let threads = self.nested.remove(&review.id).unwrap_or_default();
        let is_open = (has_body || !threads.is_empty()) && self.is_open(&entry);
        let color = summary::verdict_color(review.verdict, theme);

        let verdict = match review.verdict {
            Verdict::Commented => "reviewed".to_owned(),
            verdict => format!(
                "{} {}",
                summary::verdict_glyph(verdict),
                verdict.label()
            ),
        };
        let header = self.header(
            if has_body || !threads.is_empty() {
                marker(is_open)
            } else {
                "  "
            },
            &review.author,
            vec![card_span(verdict, color, Modifier::BOLD, theme)],
            &review.submitted_at,
        );
        self.push_entry(entry, color, header, None);

        if !is_open {
            return;
        }
        if has_body {
            self.push_markdown(&review.id, &review.body, color);
        }

        let width = self.body_width;
        self.indent = NEST;
        self.body_width = width.saturating_sub(NEST);
        for thread in threads {
            self.thread(thread);
        }
        self.indent = 0;
        self.body_width = width;
    }

    fn thread(&mut self, thread: &ReviewThread) {
        let theme = self.view.theme;
        let state = ThreadState::of(thread);
        let color = state.color(theme);
        let entry = Entry::Thread(Arc::clone(&thread.id));
        let is_open = self
            .view
            .folds
            .is_open(&Card::Thread(thread.id.clone()), state.is_settled());

        let place = match thread.line.or(thread.original_line) {
            Some(line) if !thread.is_file_level => {
                format!("{}:{line}", thread.path)
            }
            _ => thread.path.to_string(),
        };
        let state_label = if state.is_settled() {
            format!(" · {}", state.label())
        } else {
            String::new()
        };
        let marker = format!("{} {}", state.marker(), marker(is_open));
        let header = if self.indent > 0 {
            // The review above already says who and when.
            let used = text_width(&marker) + text_width(&state_label);
            let place = truncate(&place, self.body_width.saturating_sub(used));
            vec![
                card_span(marker, theme.accent, Modifier::BOLD, theme),
                card_span(place, theme.code, Modifier::empty(), theme),
                card_span(state_label, theme.muted, Modifier::empty(), theme),
            ]
        } else {
            let first = thread.comments.first();
            let author = first
                .map_or_else(String::new, |comment| comment.author.clone());
            let at = first.map_or("", |comment| comment.created_at.as_str());

            // The path gives way first: the rest says who, when, and whether
            // it is still open.
            let without_place = self.header(&marker, &author, Vec::new(), at);
            let used = without_place.iter().map(Span::width).sum::<usize>()
                + text_width("commented on ")
                + text_width(&state_label);
            let place = truncate(&place, self.body_width.saturating_sub(used));

            self.header(
                &marker,
                &author,
                vec![
                    card_span(
                        "commented on ",
                        theme.muted,
                        Modifier::empty(),
                        theme,
                    ),
                    card_span(place, theme.code, Modifier::empty(), theme),
                    card_span(
                        state_label,
                        theme.muted,
                        Modifier::empty(),
                        theme,
                    ),
                ],
                at,
            )
        };
        self.push_entry(entry, color, header, Some(0));

        if !is_open {
            return;
        }
        for row in thread_rows(thread, self.body_width, theme, self.view.folds)
        {
            let details =
                row.comment.zip(row.details).map(|(index, details)| {
                    (thread.comments[index].id.clone(), details)
                });
            self.push(row.spans, color, row.comment, details);
        }
    }

    fn is_open(&self, entry: &Entry) -> bool {
        !self.view.closed.contains(entry.id())
    }

    fn header(
        &self,
        marker: &str,
        author: &str,
        what: Vec<Span<'static>>,
        at: &str,
    ) -> Vec<Span<'static>> {
        let theme = self.view.theme;
        let mut spans = vec![
            card_span(marker.to_owned(), theme.accent, Modifier::BOLD, theme),
            card_span(
                format!("@{author} "),
                theme.heading,
                Modifier::BOLD,
                theme,
            ),
        ];
        spans.extend(what);

        let date = crate::datetime::format_local(at);
        if !date.is_empty() {
            spans.push(card_span(
                format!(" · {date}"),
                theme.dim,
                Modifier::empty(),
                theme,
            ));
        }
        spans
    }

    fn push_entry(
        &mut self,
        entry: Entry,
        border: Color,
        header: Vec<Span<'static>>,
        comment: Option<usize>,
    ) {
        if !self.rows.all.is_empty() {
            self.rows.all.push(Row {
                spans: Vec::new(),
                border: None,
                entry: None,
                comment: None,
                details: None,
                indent: 0,
            });
        }

        self.rows.starts.push(self.rows.all.len());
        self.rows.entries.push(entry);
        self.push(header, border, comment, None);
    }

    fn push_row(&mut self, spans: Vec<Span<'static>>, border: Color) {
        self.push(spans, border, None, None);
    }

    fn push(
        &mut self,
        spans: Vec<Span<'static>>,
        border: Color,
        comment: Option<usize>,
        details: Option<(Arc<str>, usize)>,
    ) {
        self.rows.all.push(Row {
            spans,
            border: Some(border),
            entry: Some(self.rows.entries.len() - 1),
            comment,
            details,
            indent: self.indent,
        });
    }

    fn push_markdown(&mut self, id: &Arc<str>, body: &str, border: Color) {
        let theme = self.view.theme;
        let toggled = self.view.folds.toggled(id);
        for block in
            markdown::render_blocks(body, self.body_width, theme, &toggled)
        {
            match block {
                MarkdownBlock::Text(line) => self.push_row(line.spans, border),
                MarkdownBlock::Summary { line, details } => {
                    self.push(
                        line.spans,
                        border,
                        None,
                        Some((id.clone(), details)),
                    );
                }
                MarkdownBlock::Image { url, alt } => {
                    for spans in
                        rows::image_rows(&url, &alt, self.body_width, theme)
                    {
                        self.push_row(spans, border);
                    }
                }
            }
        }
    }
}

const fn marker(is_open: bool) -> &'static str {
    if is_open { "▾ " } else { "▸ " }
}
