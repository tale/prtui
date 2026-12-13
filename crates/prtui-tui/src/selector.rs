//! The landing page: every open pull request, and a summary of the one under
//! the cursor.
//!
//! Keys reach it through the same keymap the review surface uses, so a count, a
//! half-page scroll and a search mean here what they mean there.

use crate::app::action::Action;
use crate::app::keymap::{Keymap, Resolution};
use crate::app::mode::Mode;
use crate::app::search::Query;
use crate::layout::{panel_area, panel_inner, theme_panel_area, theme_rows};
use crate::overview::{self, FoldState};
use crate::renderer::{Schemes, Theme, choices};
use crate::ui::{self, SPINNER};
use crate::vim::Cursor;
use prtui_core::{
    Changes, PullRequestList, PullRequestListItem, PullRequestListScope,
    PullRequestOverview, PullRequestTarget, ReviewRequest, ReviewStatus,
};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, HighlightSpacing, Paragraph, Row,
    Table, TableState,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use termina::event::{KeyCode, KeyEvent, Modifiers};

/// The selector's keymap, in the same notation as the review surface's.
///
/// `K` is bound where an editor puts hover: the summary of the thing under the
/// cursor, without leaving the list to get it.
const KEYS: &[(&str, &str, &str)] = &[
    ("no", "j", "move-down"),
    ("no", "k", "move-up"),
    ("no", "<Down>", "move-down"),
    ("no", "<Up>", "move-up"),
    ("no", "<C-d>", "half-page-down"),
    ("no", "<C-u>", "half-page-up"),
    ("no", "gg", "goto-first-line"),
    ("no", "G", "goto-last-line"),
    ("no", ":", "command-line"),
    ("c", "<CR>", "run-command-line"),
    ("c", "<Esc>", "cancel-command-line"),
    ("c", "<C-c>", "cancel-command-line"),
    ("n", "/", "find"),
    ("n", "K", "overview"),
    ("no", "gx", "open"),
    ("no", "gy", "yank-pull-request"),
    ("no", "<CR>", "activate"),
    ("n", "q", "quit"),
    ("n", "<Esc>", "escape"),
    ("o", "K", "close-panel"),
    ("o", "q", "close-panel"),
    ("o", "<Esc>", "close-panel"),
    ("f", "<CR>", "accept-filter"),
    ("f", "<Esc>", "cancel-filter"),
    ("f", "<Down>", "move-down"),
    ("f", "<Up>", "move-up"),
    ("t", "j", "move-down"),
    ("t", "k", "move-up"),
    ("t", "<Down>", "move-down"),
    ("t", "<Up>", "move-up"),
    ("t", "<C-d>", "half-page-down"),
    ("t", "<C-u>", "half-page-up"),
    ("t", "gg", "goto-first-line"),
    ("t", "G", "goto-last-line"),
    ("t", "/", "find"),
    ("t", "<CR>", "pick-theme"),
    ("t", "q", "close-panel"),
    ("t", "<Esc>", "close-panel"),
    ("s", "<CR>", "accept-search"),
    ("s", "<Esc>", "cancel-search"),
    ("nofts", "<C-c>", "quit"),
];

/// Rows of chrome the table spends before its first pull request: the header
/// and the blank row under it.
const HEADER_ROWS: u16 = 2;

/// Result of work the selector asked the runtime to execute.
pub enum Message {
    /// A completed pull request listing.
    Listed(u64, Result<PullRequestList, String>),
    /// Details for already displayed rows.
    Details(u64, Result<Vec<PullRequestListItem>, String>),
    /// A completed overview for the named pull request.
    Overview(
        u64,
        Arc<PullRequestTarget>,
        Result<Box<PullRequestOverview>, String>,
    ),
    /// An external action that failed.
    Failed(String),
}

/// Work the selector delegates to the runtime.
pub enum Effect {
    FetchListing(u64),
    /// Fetch an overview for a pull request.
    FetchOverview(u64, Arc<PullRequestTarget>),
    /// Open a pull request in the browser.
    Open(PullRequestTarget),
    /// Put a pull request's link on the clipboard.
    Copy(PullRequestTarget),
    /// Color the selector with these schemes.
    Theme(Schemes),
}

/// What the selector has to paint. The listing is read on its own task, and a
/// failure is shown in the frame rather than tearing the session down.
enum Listing {
    Loading,
    Ready(PullRequestList),
    Failed(String),
}

impl Listing {
    const fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    const fn rows(&self) -> Option<&PullRequestList> {
        match self {
            Self::Ready(pull_requests) => Some(pull_requests),
            _ => None,
        }
    }

    fn len(&self) -> usize {
        self.rows().map_or(0, PullRequestList::len)
    }
}

/// The overview panel, pinned to the pull request it was opened on the way an
/// editor's hover is pinned to the symbol under the cursor.
struct Panel {
    target: Arc<PullRequestTarget>,
    /// The table is covered while the panel is open, so keep the identity the
    /// reader selected in the panel itself.
    title: String,
    state: PanelState,
    /// The line the panel is reading, which is what the motions move and the
    /// frame scrolls to follow.
    cursor: Cursor,
    /// A busy repository reports dozens of checks, so they open on the tally
    /// and the list is asked for with `↵`.
    folds: FoldState,
}

/// The list `:theme` opens, which recolors the selector as the cursor moves.
struct ThemeList {
    cursor: Cursor,
    /// The theme in use when the list opened, which closing it restores.
    origin: Schemes,
    /// The `/` line, which jumps to the first theme it names.
    query: String,
    /// The row `/` was opened on, which cancelling puts back.
    before_find: usize,
}

impl ThemeList {
    fn selected(&self) -> Effect {
        Effect::Theme(choices()[self.cursor.index].schemes)
    }
}

enum PanelState {
    Loading,
    Ready(Box<PullRequestOverview>),
    Failed(String),
}

pub struct Selector {
    listing: Listing,
    cursor: Cursor,
    mode: Mode,
    keymap: Keymap,
    /// The `/` line, which narrows the list on every keystroke rather than on
    /// the one that ends it.
    filter: String,
    command_line: String,
    listing_generation: u64,
    overview_generation: u64,
    is_refreshing: bool,
    /// The rows the filter leaves, as indices into the listing.
    visible: Vec<usize>,
    /// The row `/` was opened on, which cancelling puts back.
    snapshot: Option<usize>,
    panel: Option<Panel>,
    themes: Option<ThemeList>,
    status: String,
    loading_frame: usize,
    is_done: bool,
    chosen: Option<PullRequestTarget>,
}

impl Default for Selector {
    fn default() -> Self {
        Self::new()
    }
}

impl Selector {
    /// Creates a selector waiting for its initial listing.
    pub fn new() -> Self {
        Self {
            listing: Listing::Loading,
            cursor: Cursor::default(),
            mode: Mode::Normal,
            keymap: Keymap::from_table(KEYS),
            filter: String::new(),
            command_line: String::new(),
            listing_generation: 0,
            overview_generation: 0,
            is_refreshing: false,
            visible: Vec::new(),
            snapshot: None,
            panel: None,
            themes: None,
            status: String::new(),
            loading_frame: 0,
            is_done: false,
            chosen: None,
        }
    }

    /// Whether a loading animation should advance.
    pub const fn is_waiting(&self) -> bool {
        self.is_refreshing
            || self.listing.is_loading()
            || matches!(
                self.panel,
                Some(Panel {
                    state: PanelState::Loading,
                    ..
                })
            )
    }

    /// The row the cursor is on, when the filter leaves one.
    fn selected(&self) -> Option<usize> {
        (!self.visible.is_empty()).then_some(self.cursor.index)
    }

    fn target(&self) -> Option<PullRequestTarget> {
        let row = *self.visible.get(self.cursor.index)?;

        Some(self.listing.rows()?.get(row)?.target.clone())
    }

    /// Reruns the filter, keeping the cursor on the pull request it was on
    /// when that one survives the narrowing.
    fn sync_visible(&mut self, viewport: usize) {
        let current = self.visible.get(self.cursor.index).copied();
        let Some(pull_requests) = self.listing.rows() else {
            self.visible.clear();
            return;
        };

        self.visible = match Query::new(&self.filter) {
            None => (0..pull_requests.len()).collect(),
            Some(query) => (0..pull_requests.len())
                .filter(|index| {
                    pull_requests.get(*index).is_some_and(|item| {
                        query.is_match(&row_text(item, pull_requests.scope))
                    })
                })
                .collect(),
        };

        let landing = current
            .and_then(|row| self.visible.iter().position(|shown| *shown == row))
            .unwrap_or(0);
        self.cursor.jump(
            landing,
            self.visible.len(),
            self.list_viewport(viewport),
        );
    }

    /// Puts the cursor back on one pull request of the listing, by the index
    /// the listing itself uses.
    fn land_on(&mut self, row: usize, viewport: usize) {
        let landing = self
            .visible
            .iter()
            .position(|shown| *shown == row)
            .unwrap_or(0);

        self.cursor.jump(
            landing,
            self.visible.len(),
            self.list_viewport(viewport),
        );
    }

    // Measured against the listing as it stands, since a load or a filter
    // can change the headings after the frame was measured.
    fn list_viewport(&self, rows: usize) -> usize {
        rows.saturating_sub(heading_lines(self)).max(1)
    }

    /// Applies one runtime result.
    pub fn receive(&mut self, message: Message, metrics: Metrics) {
        let viewport = metrics.viewport;
        match message {
            Message::Listed(generation, outcome) => {
                if generation != self.listing_generation {
                    return;
                }

                self.is_refreshing = false;
                match outcome {
                    Ok(mut pull_requests) => {
                        // Bands only help when something reaches the reader;
                        // otherwise the whole listing would sit dimmed under
                        // "others".
                        let reaches_reader =
                            pull_requests.items.iter().any(|item| {
                                matches!(
                                    band(item),
                                    Some(Band::Viewer | Band::Teams)
                                )
                            });
                        if !reaches_reader {
                            for item in &mut pull_requests.items {
                                item.review_request = None;
                            }
                        }

                        // What was asked of the reader leads; the provider's
                        // order holds within each band.
                        pull_requests.items.sort_by(|left, right| {
                            band(left).cmp(&band(right))
                        });
                        let target = self.target();
                        self.listing = Listing::Ready(pull_requests);
                        self.sync_visible(viewport);
                        if let Some(target) = target {
                            let row = self.listing.rows().and_then(|list| {
                                list.items.iter().position(|item| {
                                    item.target.number == target.number
                                        && item.target.repo == target.repo
                                })
                            });
                            if let Some(row) = row {
                                self.land_on(row, viewport);
                            }
                        }
                        self.status.clear();
                    }
                    Err(err) if self.listing.rows().is_some() => {
                        self.status =
                            format!("error: refreshing pull requests: {err}");
                    }
                    Err(err) => {
                        self.listing = Listing::Failed(format!("error: {err}"));
                    }
                }
            }
            Message::Details(generation, outcome) => {
                if generation != self.listing_generation {
                    return;
                }
                let Listing::Ready(list) = &mut self.listing else {
                    return;
                };
                match outcome {
                    Ok(details) => {
                        for detail in details {
                            if let Some(item) =
                                list.items.iter_mut().find(|item| {
                                    item.target.repo == detail.target.repo
                                        && item.target.number
                                            == detail.target.number
                                })
                            {
                                item.review_status = detail.review_status;
                                item.changes = detail.changes;
                            }
                        }
                    }
                    Err(error) => {
                        self.status =
                            format!("error: loading list details: {error}");
                    }
                }
            }
            Message::Overview(generation, target, overview) => {
                if generation == self.overview_generation {
                    self.set_overview(&target, overview);
                }
            }
            Message::Failed(error) => self.status = format!("error: {error}"),
        }
    }

    /// Reports the rows currently displayed in the list.
    pub fn visible_rows(
        &self,
        metrics: Metrics,
    ) -> Option<(u64, Vec<PullRequestListItem>)> {
        if self.is_refreshing || self.panel.is_some() || self.is_done {
            return None;
        }
        let list = self.listing.rows()?;
        // The table pulls rows above the scroll into the room the headings
        // leave once they scroll away.
        let headings = heading_lines(self);
        let rows = self
            .visible
            .iter()
            .skip(self.cursor.scroll.saturating_sub(headings))
            .take(metrics.viewport)
            .map(|index| list.items[*index].clone())
            .collect();
        Some((self.listing_generation, rows))
    }

    /// A summary that arrives after the panel moved on belongs to nothing on
    /// screen, so it is dropped rather than painted over the panel that
    /// replaced it.
    fn set_overview(
        &mut self,
        target: &PullRequestTarget,
        overview: Result<Box<PullRequestOverview>, String>,
    ) {
        let Some(panel) = self.panel.as_mut() else {
            return;
        };

        if panel.target.number != target.number
            || panel.target.repo.slug() != target.repo.slug()
        {
            return;
        }

        panel.state = match overview {
            Ok(overview) => PanelState::Ready(overview),
            Err(err) => PanelState::Failed(format!("error: {err}")),
        };
    }

    /// One keystroke, resolved against the keymap and applied. Answers with the
    /// pull request to summarize, which the caller fetches.
    /// Applies one key and returns any work it requests.
    pub fn press(&mut self, key: KeyEvent, metrics: Metrics) -> Option<Effect> {
        match self.keymap.resolve(self.mode, key) {
            Resolution::Action(action) => self.apply(&action, metrics),
            Resolution::Pending => None,
            Resolution::Unbound => self.type_key(key, metrics),
        }
    }

    fn apply(&mut self, action: &Action, metrics: Metrics) -> Option<Effect> {
        let viewport = metrics.viewport;
        match action {
            Action::Refresh => return Some(self.refresh()),
            Action::StartCommandLine => {
                self.command_line.clear();
                self.set_mode(Mode::CommandLine);
            }
            Action::CancelCommandLine => {
                self.set_mode(if self.panel.is_some() {
                    Mode::Overview
                } else {
                    Mode::Normal
                });
            }
            Action::RunCommandLine => {
                self.set_mode(if self.panel.is_some() {
                    Mode::Overview
                } else {
                    Mode::Normal
                });
                match crate::app::ex::parse(&self.command_line) {
                    Ok(Some(
                        action @ (Action::Refresh
                        | Action::Quit
                        | Action::OpenInBrowser
                        | Action::YankPullRequest
                        | Action::OpenThemes
                        | Action::SetTheme(_)),
                    )) => {
                        return self.apply(&action, metrics);
                    }
                    Ok(None) => {}
                    Ok(Some(_)) => {
                        self.status = "command unavailable on dashboard".into();
                    }
                    Err(error) => self.status = format!("error: {error}"),
                }
            }
            Action::OpenThemes => self.open_themes(metrics),
            Action::SetTheme(schemes) => return Some(Effect::Theme(*schemes)),
            Action::Move(motion) if self.themes.is_some() => {
                let themes = self.themes.as_mut()?;
                let len = choices().len();
                themes.cursor.apply(*motion, len, metrics.themes_viewport);
                return Some(themes.selected());
            }
            Action::PickTheme => {
                self.themes = None;
                self.set_mode(Mode::Normal);
            }
            Action::CloseOverlay if self.themes.is_some() => {
                let origin = self.themes.take()?.origin;
                self.set_mode(Mode::Normal);
                return Some(Effect::Theme(origin));
            }
            Action::StartFind if self.mode == Mode::Themes => {
                let themes = self.themes.as_mut()?;
                themes.query.clear();
                themes.before_find = themes.cursor.index;
                self.set_mode(Mode::Search);
            }
            Action::AcceptSearch => self.set_mode(Mode::Themes),
            Action::CancelSearch => {
                let themes = self.themes.as_mut()?;
                let row = themes.before_find;
                themes.cursor.jump(
                    row,
                    choices().len(),
                    metrics.themes_viewport,
                );
                self.set_mode(Mode::Themes);
                return self.themes.as_ref().map(ThemeList::selected);
            }
            Action::Move(motion) => {
                match self.panel.as_mut() {
                    Some(panel) => {
                        let len =
                            panel_len(panel, metrics.width, metrics.theme);
                        panel.cursor.apply(*motion, len, viewport);
                    }
                    None => {
                        self.cursor.apply(
                            *motion,
                            self.visible.len(),
                            self.list_viewport(viewport),
                        );
                    }
                }
                self.status.clear();
            }
            // Inside the panel `<CR>` opens what the cursor is on, which is
            // the fold on its own row and the pull request everywhere else.
            Action::Activate
                if self.is_on_fold(metrics.width, metrics.theme) =>
            {
                self.toggle_fold(metrics);
            }
            Action::Activate => {
                self.chosen = self.target();
                self.is_done = self.chosen.is_some();
            }
            Action::Quit => self.is_done = true,
            Action::Escape => {
                if self.filter.is_empty() {
                    self.status = "press q to quit".into();
                    return None;
                }

                self.filter.clear();
                self.sync_visible(viewport);
            }
            Action::OpenOverview => {
                let target = self.open_panel()?;
                return Some(Effect::FetchOverview(
                    self.overview_generation,
                    target,
                ));
            }
            Action::OpenInBrowser => {
                let target = self.target()?;
                return Some(Effect::Open(target));
            }
            Action::YankPullRequest => {
                let target = self.target()?;
                self.status = "yanked pull request link".into();
                return Some(Effect::Copy(target));
            }
            Action::CloseOverlay => self.close_panel(),
            // The line starts empty each time: the list it narrows is right
            // there, so there is nothing to recall.
            Action::StartFind => {
                self.snapshot = self.visible.get(self.cursor.index).copied();
                self.filter.clear();
                self.sync_visible(viewport);
                self.set_mode(Mode::Filter);
            }
            Action::AcceptFileFilter => {
                self.snapshot = None;
                self.set_mode(Mode::Normal);
            }
            Action::CancelFileFilter => {
                self.filter.clear();
                self.sync_visible(viewport);

                if let Some(row) = self.snapshot.take() {
                    self.land_on(row, viewport);
                }
                self.set_mode(Mode::Normal);
            }
            _ => {}
        }

        None
    }

    fn type_key(&mut self, key: KeyEvent, metrics: Metrics) -> Option<Effect> {
        if self.mode == Mode::Search {
            return self.find_theme(key, metrics.themes_viewport);
        }

        if self.mode == Mode::CommandLine {
            match key.code {
                KeyCode::Char(character)
                    if !key.modifiers.contains(Modifiers::CONTROL) =>
                {
                    self.command_line.push(character);
                }
                KeyCode::Backspace => {
                    self.command_line.pop();
                }
                _ => {}
            }
            return None;
        }

        if self.mode != Mode::Filter {
            return None;
        }

        match key.code {
            KeyCode::Char(character)
                if !key.modifiers.contains(Modifiers::CONTROL) =>
            {
                self.filter.push(character);
            }
            KeyCode::Backspace => {
                self.filter.pop();
            }
            _ => return None,
        }

        self.sync_visible(metrics.viewport);
        None
    }

    fn open_themes(&mut self, metrics: Metrics) {
        let current = metrics.theme.schemes;
        let index = choices()
            .iter()
            .position(|choice| choice.schemes == current)
            .unwrap_or(0);
        let mut cursor = Cursor::default();
        cursor.jump(index, choices().len(), metrics.themes_viewport);

        self.panel = None;
        self.themes = Some(ThemeList {
            cursor,
            origin: current,
            query: String::new(),
            before_find: index,
        });
        self.set_mode(Mode::Themes);
    }

    // Jumps as the query is typed, so the theme it lands on shows at once.
    fn find_theme(&mut self, key: KeyEvent, viewport: usize) -> Option<Effect> {
        let themes = self.themes.as_mut()?;
        match key.code {
            KeyCode::Char(character)
                if !key.modifiers.contains(Modifiers::CONTROL) =>
            {
                themes.query.push(character);
            }
            KeyCode::Backspace => {
                themes.query.pop();
            }
            _ => return None,
        }

        let query = themes.query.to_lowercase();
        let found = choices()
            .iter()
            .position(|choice| choice.name.contains(&query))?;
        themes.cursor.jump(found, choices().len(), viewport);
        Some(themes.selected())
    }

    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.keymap.clear();
    }

    fn open_panel(&mut self) -> Option<Arc<PullRequestTarget>> {
        let row = *self.visible.get(self.cursor.index)?;
        let pull_requests = self.listing.rows()?;
        let item = pull_requests.get(row)?;
        let title = item.title.clone();
        let target = Arc::new(item.target.clone());

        self.overview_generation = self.overview_generation.wrapping_add(1);
        self.panel = Some(Panel {
            target: Arc::clone(&target),
            title,
            state: PanelState::Loading,
            cursor: Cursor::default(),
            folds: FoldState::default(),
        });
        self.set_mode(Mode::Overview);

        Some(target)
    }

    /// Whether the panel's cursor is parked on the checks fold.
    fn is_on_fold(&self, width: usize, theme: Theme) -> bool {
        let Some(panel) = self.panel.as_ref() else {
            return false;
        };
        let PanelState::Ready(_) = &panel.state else {
            return false;
        };

        panel_rows(panel, width, theme, self.loading_frame)
            .fold_at(panel.cursor.index)
            .is_some()
    }

    fn toggle_fold(&mut self, metrics: Metrics) {
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        let rows =
            panel_rows(panel, metrics.width, metrics.theme, self.loading_frame);
        let Some(fold) = rows.fold_at(panel.cursor.index).cloned() else {
            return;
        };

        panel.folds.toggle(&fold);

        let len = panel_len(panel, metrics.width, metrics.theme);
        panel.cursor.jump(panel.cursor.index, len, metrics.viewport);
    }

    fn close_panel(&mut self) {
        self.panel = None;
        self.set_mode(Mode::Normal);
    }

    /// A review returns to the list exactly where it left it. Only transient
    /// panel state is discarded; the listing, filter and cursor remain useful.
    /// Restores the list after returning from a review.
    pub fn resume(&mut self) {
        self.is_done = false;
        self.chosen = None;
        self.panel = None;
        self.status.clear();
        self.set_mode(Mode::Normal);
    }

    /// Reloads the open overview or the list, preserving its rows and filter.
    pub fn refresh(&mut self) -> Effect {
        if let Some(panel) = &mut self.panel {
            self.overview_generation = self.overview_generation.wrapping_add(1);
            panel.state = PanelState::Loading;
            return Effect::FetchOverview(
                self.overview_generation,
                panel.target.clone(),
            );
        }

        self.listing_generation = self.listing_generation.wrapping_add(1);
        self.is_refreshing = true;
        self.close_panel();
        self.status = "refreshing…".into();
        Effect::FetchListing(self.listing_generation)
    }

    /// Advances the loading animation by one frame.
    pub const fn advance_loading(&mut self) {
        self.loading_frame = self.loading_frame.wrapping_add(1);
    }

    /// Whether selection has finished for this visit.
    pub const fn is_done(&self) -> bool {
        self.is_done
    }

    /// Takes the pull request chosen by the reader.
    pub const fn take_chosen(&mut self) -> Option<PullRequestTarget> {
        self.chosen.take()
    }
}

fn panel_len(panel: &Panel, width: usize, theme: Theme) -> usize {
    panel_rows(panel, width, theme, 0).len()
}

fn panel_rows(
    panel: &Panel,
    width: usize,
    theme: Theme,
    loading_frame: usize,
) -> overview::Rows {
    match &panel.state {
        PanelState::Ready(value) => overview::build(
            &value.summary,
            &value.body,
            &value.discussion,
            &value.reviews,
            &panel.folds,
            width,
            theme,
        ),
        PanelState::Loading => overview::Rows {
            lines: vec![spinner_line(loading_frame, "loading overview", theme)],
            folds: vec![None],
        },
        PanelState::Failed(failure) => overview::Rows {
            lines: vec![Line::styled(
                failure.clone(),
                Style::default().fg(theme.danger),
            )],
            folds: vec![None],
        },
    }
}

/// What a search runs against: everything the row shows.
fn row_text(item: &PullRequestListItem, scope: PullRequestListScope) -> String {
    let repository = if scope == PullRequestListScope::User {
        item.target.repo.slug()
    } else {
        String::new()
    };

    format!(
        "{repository} #{} {} @{}",
        item.target.number, item.title, item.author,
    )
}

/// Frame dimensions needed to route selector input.
#[derive(Clone, Copy)]
pub struct Metrics {
    viewport: usize,
    width: usize,
    themes_viewport: usize,
    theme: Theme,
}

/// Measures the active selector surface.
pub fn metrics(area: Rect, selector: &Selector, theme: Theme) -> Metrics {
    let (body, _) = split(area);

    let (viewport, width) = match selector.panel {
        Some(_) => {
            let inner = panel_inner(panel_area(body));
            (inner.height as usize, inner.width as usize)
        }
        None => (usize::from(body.height.saturating_sub(2 + HEADER_ROWS)), 0),
    };

    Metrics {
        viewport,
        width,
        themes_viewport: panel_inner(theme_panel_area(body)).height.into(),
        theme,
    }
}

/// The list, and the status bar under it.
fn split(area: Rect) -> (Rect, Rect) {
    let panes = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(area);

    (panes[0], panes[1])
}

/// Draws the selector without mutating its state.
pub fn draw(frame: &mut Frame, selector: &Selector, theme: Theme) {
    let (area, status) = split(frame.area());
    let metrics = metrics(frame.area(), selector, theme);
    draw_status(frame, selector, status, metrics, theme);

    let title = match selector.listing.rows() {
        Some(pull_requests) => {
            format!(" open pull requests · {} ", pull_requests.len())
        }
        None => " open pull requests ".to_string(),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(Line::styled(
            title,
            Style::default()
                .fg(theme.heading)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);

    let pull_requests = match &selector.listing {
        Listing::Ready(pull_requests) => pull_requests,
        Listing::Loading => {
            frame.render_widget(block, area);
            draw_centered(
                frame,
                inner,
                spinner_line(
                    selector.loading_frame,
                    "loading pull requests",
                    theme,
                ),
            );
            draw_themes(frame, selector, area, theme);
            return;
        }
        Listing::Failed(failure) => {
            frame.render_widget(block, area);
            draw_centered(
                frame,
                inner,
                Line::styled(
                    failure.clone(),
                    Style::default().fg(theme.danger),
                ),
            );
            draw_themes(frame, selector, area, theme);
            return;
        }
    };

    draw_table(frame, selector, pull_requests, block, area, theme);

    if selector.visible.is_empty() {
        let empty = if selector.filter.is_empty() {
            "no open pull requests"
        } else {
            "nothing matches"
        };

        draw_centered(
            frame,
            inner,
            Line::styled(empty, Style::default().fg(theme.dim)),
        );
    }

    draw_panel(frame, selector, area, metrics, theme);
    draw_themes(frame, selector, area, theme);
}

fn draw_table(
    frame: &mut Frame,
    selector: &Selector,
    pull_requests: &PullRequestList,
    block: Block<'static>,
    area: Rect,
    theme: Theme,
) {
    let mut headers = vec![Cell::from("STATUS")];
    let mut widths = vec![Constraint::Length(18)];
    let has_repository_column =
        pull_requests.scope == PullRequestListScope::User;
    if has_repository_column {
        headers.push(Cell::from("REPOSITORY"));
        widths.push(Constraint::Length(28));
    }
    headers.extend([
        Cell::from("PR"),
        Cell::from("AUTHOR"),
        Cell::from("TITLE"),
        Cell::from("DIFF"),
    ]);
    widths.extend([
        Constraint::Length(8),
        Constraint::Length(16),
        Constraint::Fill(1),
        Constraint::Length(13),
    ]);

    let header = Row::new(headers)
        .style(
            Style::default()
                .fg(theme.muted)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(1);
    // The cursor walks pull requests only, so where it and the scroll land
    // among the drawn rows has to account for the headings between them.
    // Headings are painted over blank rows afterwards, since a table cell is
    // too narrow to hold one.
    let mut rows = Vec::with_capacity(selector.visible.len());
    let mut headings = Vec::new();
    let mut offset = 0;
    let mut selected = None;
    let mut previous = None;

    for (position, index) in selector.visible.iter().enumerate() {
        let item = &pull_requests.items[*index];
        let band = band(item);
        let is_new_band = band.is_some() && band != previous;

        if let Some(band) = band.as_ref().filter(|_| is_new_band) {
            if previous.is_some() {
                rows.push(Row::new([""]));
            }
            let members: Vec<_> = selector.visible[position..]
                .iter()
                .map(|index| &pull_requests.items[*index])
                .take_while(|member| self::band(member).as_ref() == Some(band))
                .collect();
            headings.push((rows.len(), heading_line(band, &members, theme)));
            rows.push(Row::new([""]));
        }
        if position == selector.cursor.scroll {
            offset = rows.len() - usize::from(is_new_band);
        }
        if selector.selected() == Some(position) {
            selected = Some(rows.len());
        }

        rows.push(pull_request_row(
            item,
            band == Some(Band::Others),
            has_repository_column,
            theme,
        ));
        previous = band;
    }

    let row_count = rows.len();
    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .column_spacing(2)
        .highlight_symbol(" ▍")
        .highlight_spacing(HighlightSpacing::Always)
        .row_highlight_style(
            Style::default()
                .bg(theme.cursor)
                .add_modifier(Modifier::BOLD),
        );

    // The cursor's viewport keeps room for every heading, so near the end,
    // where they have scrolled away, the table is pulled up to fill it.
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let body_height = inner.height.saturating_sub(HEADER_ROWS);
    let offset = offset.min(row_count.saturating_sub(body_height.into()));
    let mut state = TableState::default()
        .with_selected(selected)
        .with_offset(offset);
    frame.render_stateful_widget(table, area, &mut state);

    // Past the header, and past the gutter the cursor bar is drawn in.
    for (row, line) in headings {
        let Some(line_offset) = row
            .checked_sub(state.offset())
            .and_then(|line| u16::try_from(line).ok())
            .filter(|line| *line < body_height)
        else {
            continue;
        };

        frame.render_widget(
            Paragraph::new(line),
            Rect {
                x: inner.x + 2,
                y: inner.y + HEADER_ROWS + line_offset,
                width: inner.width.saturating_sub(2),
                height: 1,
            },
        );
    }
}

// A draft is not asking anyone yet, so it waits with the rest until it is
// marked ready.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Band {
    Viewer,
    Teams,
    Others,
}

fn band(item: &PullRequestListItem) -> Option<Band> {
    let request = item.review_request.as_ref()?;
    if matches!(item.review_status, ReviewStatus::Draft) {
        return Some(Band::Others);
    }

    Some(match request {
        ReviewRequest::Viewer => Band::Viewer,
        ReviewRequest::Teams(_) => Band::Teams,
        ReviewRequest::Others => Band::Others,
    })
}

fn heading_lines(selector: &Selector) -> usize {
    let Some(list) = selector.listing.rows() else {
        return 0;
    };
    let mut headings: usize = 0;
    let mut previous = None;

    for index in &selector.visible {
        let band = band(&list.items[*index]);
        if band.is_some() && band != previous {
            headings += 1;
        }
        previous = band;
    }

    (headings * 2).saturating_sub(1)
}

// Your teams are named together, since one pull request often asks several
// of them at once.
fn heading_line(
    band: &Band,
    members: &[&PullRequestListItem],
    theme: Theme,
) -> Line<'static> {
    let (label, color) = match band {
        Band::Viewer => ("you".to_owned(), theme.heading),
        Band::Teams => {
            let teams: BTreeSet<&str> = members
                .iter()
                .filter_map(|item| match &item.review_request {
                    Some(ReviewRequest::Teams(teams)) => {
                        Some(teams.iter().map(String::as_str))
                    }
                    _ => None,
                })
                .flatten()
                .collect();

            (
                teams.into_iter().collect::<Vec<_>>().join(", "),
                theme.heading,
            )
        }
        Band::Others => ("others".to_owned(), theme.dim),
    };

    Line::from(vec![
        Span::styled(
            label,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" · {}", members.len()),
            Style::default().fg(theme.dim),
        ),
    ])
}

fn pull_request_row(
    item: &PullRequestListItem,
    is_dimmed: bool,
    has_repository_column: bool,
    theme: Theme,
) -> Row<'static> {
    let tone =
        |color| Style::default().fg(if is_dimmed { theme.dim } else { color });

    let mut cells = vec![status_cell(&item.review_status, is_dimmed, theme)];
    if has_repository_column {
        cells
            .push(Cell::from(item.target.repo.slug()).style(tone(theme.muted)));
    }
    cells.extend([
        Cell::from(format!("#{}", item.target.number))
            .style(tone(theme.warning)),
        Cell::from(format!("@{}", item.author)).style(tone(theme.accent)),
        Cell::from(item.title.clone()).style(tone(theme.code)),
        changes_cell(item.changes, is_dimmed, theme),
    ]);

    Row::new(cells)
}

fn draw_panel(
    frame: &mut Frame,
    selector: &Selector,
    area: Rect,
    metrics: Metrics,
    theme: Theme,
) {
    let Some(panel) = selector.panel.as_ref() else {
        return;
    };

    let outer = panel_area(area);
    let rows = panel_rows(panel, metrics.width, theme, selector.loading_frame);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(Line::styled(
            format!(
                " {} #{} · {} ",
                panel.target.repo.slug(),
                panel.target.number,
                panel.title
            ),
            Style::default()
                .fg(theme.heading)
                .add_modifier(Modifier::BOLD),
        ));
    // A row of padding inside each border, so the panel reads as a panel
    // rather than as a second pane.
    let inner = panel_inner(outer);

    frame.render_widget(Clear, outer);
    frame.render_widget(block, outer);

    // The cursor is a painted row rather than a terminal cursor, the way the
    // tree and the diff carry theirs.
    let width = inner.width as usize;
    let visible: Vec<Line> = rows
        .lines
        .into_iter()
        .enumerate()
        .skip(panel.cursor.scroll)
        .take(inner.height as usize)
        .map(|(row, line)| {
            if row == panel.cursor.index {
                ui::cursor_line(line, width, theme)
            } else {
                line
            }
        })
        .collect();

    frame.render_widget(Paragraph::new(visible), inner);
}

fn draw_themes(
    frame: &mut Frame,
    selector: &Selector,
    area: Rect,
    theme: Theme,
) {
    let Some(themes) = selector.themes.as_ref() else {
        return;
    };

    let outer = theme_panel_area(area);
    let inner = panel_inner(outer);
    let block = ui::docked_block(" themes ".to_owned(), theme.accent);
    frame.render_widget(Clear, outer);
    frame.render_widget(block, outer);

    let width = inner.width as usize;
    let visible: Vec<Line> = theme_rows(theme, inner.width)
        .into_iter()
        .enumerate()
        .skip(themes.cursor.scroll)
        .take(inner.height as usize)
        .map(|(row, line)| {
            if row == themes.cursor.index {
                ui::cursor_line(line, width, theme)
            } else {
                line
            }
        })
        .collect();

    frame.render_widget(Paragraph::new(visible), inner);
}

/// The same bar the review surface wears, so the mode, the `/` line and the
/// keys sit where the reader already looks for them.
fn draw_status(
    frame: &mut Frame,
    selector: &Selector,
    area: Rect,
    metrics: Metrics,
    theme: Theme,
) {
    let bar = ui::bar_style(theme);
    let mut spans = vec![ui::mode_chip(selector.mode, theme)];

    if selector.mode == Mode::CommandLine {
        spans.push(Span::styled(
            format!("  :{}", selector.command_line),
            bar.fg(theme.heading),
        ));
    }

    if selector.mode == Mode::Filter {
        spans.push(Span::styled("  /", bar.fg(theme.purple)));
        spans
            .push(Span::styled(selector.filter.clone(), bar.fg(theme.heading)));
    }

    if let Some(themes) = selector.themes.as_ref()
        && selector.mode == Mode::Search
    {
        spans.push(Span::styled("  /", bar.fg(theme.warning)));
        spans.push(Span::styled(themes.query.clone(), bar.fg(theme.heading)));
    }

    spans.push(Span::styled(
        position(selector, metrics),
        bar.fg(theme.muted),
    ));

    let pending = selector.keymap.pending_hint();
    if !pending.is_empty() {
        spans.push(Span::styled(
            format!("   {pending}"),
            bar.fg(theme.accent).add_modifier(Modifier::BOLD),
        ));
    }

    if selector.is_waiting() {
        spans.push(Span::styled(
            format!("   {}", SPINNER[selector.loading_frame % SPINNER.len()]),
            bar.fg(theme.accent),
        ));
    }

    if !selector.status.is_empty() {
        spans.push(Span::styled(
            format!("   {}", selector.status),
            bar.fg(if selector.status.starts_with("error:") {
                theme.danger
            } else {
                theme.dim
            }),
        ));
    }

    let left_width = Line::from(spans.clone()).width();
    ui::draw_status_bar(
        frame,
        area,
        spans,
        key_hints(selector, metrics),
        &[],
        theme,
    );

    // The `/` line is typed on the bar, so the terminal cursor belongs there.
    if matches!(selector.mode, Mode::Filter | Mode::Search) {
        let column = left_width;
        if column < area.width as usize {
            frame.set_cursor_position((area.x + column as u16, area.y));
        }
    }
}

/// Where the cursor is: in the panel while one is open, otherwise in the list,
/// counted against what the filter left.
fn position(selector: &Selector, metrics: Metrics) -> String {
    if let Some(themes) = selector.themes.as_ref() {
        return format!("  {}/{}", themes.cursor.index + 1, choices().len());
    }

    if let Some(panel) = selector.panel.as_ref() {
        return format!(
            "  {}/{}",
            panel.cursor.index + 1,
            panel_len(panel, metrics.width, metrics.theme)
        );
    }

    if selector.visible.is_empty() {
        return String::new();
    }

    let shown = selector.visible.len();
    let where_in = format!("  {}/{shown}", selector.cursor.index + 1);

    if selector.filter.is_empty() {
        return where_in;
    }

    format!("{where_in} of {}", selector.listing.len())
}

fn key_hints(
    selector: &Selector,
    metrics: Metrics,
) -> &'static [(&'static str, &'static str)] {
    if selector.mode == Mode::CommandLine {
        return &[("↵", "run"), ("esc", "cancel")];
    }

    if selector.mode == Mode::Filter {
        return &[("↑↓", "move"), ("↵", "apply"), ("esc", "cancel")];
    }

    if selector.mode == Mode::Search {
        return &[("↵", "accept"), ("esc", "cancel")];
    }

    if selector.themes.is_some() {
        return &[
            ("j/k", "preview"),
            ("/", "find"),
            ("↵", "keep"),
            ("esc", "cancel"),
        ];
    }

    if selector.panel.is_some() {
        if selector.is_on_fold(metrics.width, metrics.theme) {
            return &[
                ("j/k", "move"),
                ("↵", "toggle"),
                ("gx", "browser"),
                ("esc", "close"),
            ];
        }

        return &[
            ("j/k", "move"),
            ("↵", "review"),
            ("gx", "browser"),
            ("esc", "close"),
        ];
    }

    if !selector.filter.is_empty() {
        return &[
            ("j/k", "move"),
            ("K", "overview"),
            ("↵", "review"),
            ("gx", "browser"),
            ("esc", "clear"),
        ];
    }

    &[
        ("j/k", "move"),
        ("K", "overview"),
        ("↵", "review"),
        ("gx", "browser"),
        ("/", "filter"),
        (":e", "refresh"),
        ("q", "quit"),
    ]
}

fn spinner_line(
    loading_frame: usize,
    label: &'static str,
    theme: Theme,
) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            SPINNER[loading_frame % SPINNER.len()],
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  {label}"), Style::default().fg(theme.dim)),
    ])
}

fn draw_centered(frame: &mut Frame, area: Rect, line: Line<'static>) {
    if area.is_empty() {
        return;
    }

    frame.render_widget(
        Paragraph::new(line).alignment(Alignment::Center),
        Rect {
            y: area.y + area.height.saturating_sub(1) / 2,
            height: 1,
            ..area
        },
    );
}

fn changes_cell(
    changes: Option<Changes>,
    is_dimmed: bool,
    theme: Theme,
) -> Cell<'static> {
    let Some(changes) = changes else {
        return Cell::from("");
    };
    let (added, removed) = if is_dimmed {
        (theme.dim, theme.dim)
    } else {
        (theme.success, theme.danger)
    };

    Cell::from(Line::from(vec![
        Span::styled(
            format!("+{}", changes.additions),
            Style::default().fg(added),
        ),
        Span::raw(" "),
        Span::styled(
            format!("−{}", changes.deletions),
            Style::default().fg(removed),
        ),
    ]))
}

fn status_cell(
    status: &ReviewStatus,
    is_dimmed: bool,
    theme: Theme,
) -> Cell<'static> {
    let (label, color) = match status {
        ReviewStatus::Loading => ("…", theme.dim),
        ReviewStatus::Draft => ("DRAFT", theme.dim),
        ReviewStatus::ChangesRequested => ("CHANGES REQUESTED", theme.danger),
        ReviewStatus::ReviewRequired | ReviewStatus::NoDecision => {
            ("NEEDS REVIEW", theme.warning)
        }
        ReviewStatus::Approved => ("APPROVED", theme.success),
    };
    let color = if is_dimmed { theme.dim } else { color };

    Cell::from(Line::from(Span::styled(
        label,
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use prtui_core as model;
    use prtui_core::Repo;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn pull(
        number: u32,
        title: &str,
        review_status: ReviewStatus,
    ) -> PullRequestListItem {
        PullRequestListItem {
            id: format!("PR_{number}").into(),
            target: PullRequestTarget {
                repo: Arc::new(Repo {
                    host: None,
                    namespace: "owner".into(),
                    name: "repo".into(),
                }),
                number,
            },
            title: title.into(),
            author: "alice".into(),
            review_status,
            changes: Some(model::Changes {
                additions: 12,
                deletions: 3,
            }),
            review_request: None,
        }
    }

    fn list(
        scope: PullRequestListScope,
        items: Vec<PullRequestListItem>,
    ) -> PullRequestList {
        PullRequestList { scope, items }
    }

    fn ready(pull_requests: PullRequestList) -> Selector {
        let mut selector = Selector::new();
        let metrics = frame_metrics(&selector);
        selector.receive(Message::Listed(0, Ok(pull_requests)), metrics);

        selector
    }

    #[test]
    fn refresh_keeps_the_filter_and_selected_identity_and_ignores_old_results()
    {
        let mut selector = ready(many());
        press(&mut selector, "/Change 2");
        press_key(&mut selector, KeyCode::Enter, Modifiers::NONE);
        press(&mut selector, "j");
        let number = selector.target().unwrap().number;
        press(&mut selector, ":e");
        let metrics = frame_metrics(&selector);
        let Some(Effect::FetchListing(first)) = selector
            .press(KeyEvent::new(KeyCode::Enter, Modifiers::NONE), metrics)
        else {
            panic!("expected refresh");
        };
        let Effect::FetchListing(latest) = selector.refresh() else {
            panic!("expected listing");
        };
        selector.receive(Message::Listed(first, Err("stale".into())), metrics);
        assert!(selector.is_refreshing);
        assert!(!selector.status.contains("stale"));

        let mut listing = many();
        listing.items.reverse();
        selector.receive(Message::Listed(latest, Ok(listing)), metrics);
        assert_eq!(selector.filter, "Change 2");
        assert_eq!(selector.target().unwrap().number, number);
        assert!(!selector.is_refreshing);
    }

    /// `:theme` works here as it does in a review: moving previews, `/` finds
    /// by name, Esc restores the theme the list opened on and Enter keeps one.
    #[test]
    fn the_theme_list_previews_finds_and_keeps_or_restores() {
        let mut selector = ready(many());
        let origin = frame_metrics(&selector).theme.schemes;
        let send = |selector: &mut Selector, code| {
            let key = KeyEvent::new(code, Modifiers::NONE);
            selector.press(key, frame_metrics(selector))
        };

        press(&mut selector, ":theme");
        assert!(send(&mut selector, KeyCode::Enter).is_none());
        assert_eq!(selector.mode, Mode::Themes);
        let Some(Effect::Theme(next)) = send(&mut selector, KeyCode::Char('j'))
        else {
            panic!("moving previews");
        };
        assert_ne!(next, origin);

        let Some(Effect::Theme(restored)) =
            send(&mut selector, KeyCode::Escape)
        else {
            panic!("esc restores");
        };
        assert_eq!(restored, origin);
        assert!(selector.themes.is_none());

        press(&mut selector, ":theme");
        send(&mut selector, KeyCode::Enter);
        press(&mut selector, "/zenbur");
        let Some(Effect::Theme(found)) =
            send(&mut selector, KeyCode::Char('n'))
        else {
            panic!("typing a find previews");
        };
        assert_eq!(Some(found), Schemes::parse("zenburn"));

        send(&mut selector, KeyCode::Enter);
        assert!(send(&mut selector, KeyCode::Enter).is_none());
        assert!(selector.themes.is_none());
        assert_eq!(selector.mode, Mode::Normal);
    }

    #[test]
    fn details_keep_navigation_and_failures_leave_rows_usable() {
        let mut basic = many();
        for item in &mut basic.items {
            item.review_status = ReviewStatus::Loading;
            item.changes = None;
        }
        let mut selector = ready(basic);
        press(&mut selector, "/Change 2");
        press_key(&mut selector, KeyCode::Enter, Modifiers::NONE);
        press(&mut selector, "j");
        let target = selector.target().unwrap();
        let metrics = frame_metrics(&selector);
        selector.receive(
            Message::Details(0, Err("details unavailable".into())),
            metrics,
        );
        assert_eq!(selector.target().unwrap().number, target.number);
        assert!(
            selector
                .listing
                .rows()
                .unwrap()
                .items
                .iter()
                .all(|item| item.changes.is_none())
        );
        selector.receive(Message::Details(0, Ok(many().items)), metrics);
        assert_eq!(selector.target().unwrap().number, target.number);
        assert_eq!(selector.filter, "Change 2");
        assert!(
            selector
                .listing
                .rows()
                .unwrap()
                .items
                .iter()
                .all(|item| item.changes.is_some())
        );
        selector.refresh();
        selector
            .receive(Message::Details(0, Err("stale details".into())), metrics);
        assert!(!selector.status.contains("stale"));
    }

    #[test]
    fn visible_rows_follow_scrolling_and_resizing() {
        let mut selector = ready(many());
        let mut metrics = frame_metrics(&selector);
        metrics.viewport = 7;
        assert_eq!(selector.visible_rows(metrics).unwrap().1.len(), 7);
        selector.cursor.scroll = 30;
        let (_, rows) = selector.visible_rows(metrics).unwrap();
        for (row, index) in rows.iter().zip(30..37) {
            assert_eq!(
                row.target.number,
                selector.listing.rows().unwrap().items[index].target.number
            );
        }
        metrics.viewport = 10;
        assert_eq!(selector.visible_rows(metrics).unwrap().1.len(), 10);
        selector.refresh();
        assert!(selector.visible_rows(metrics).is_none());
    }

    #[test]
    fn detail_updates_are_partial_and_cannot_cross_refresh_generations() {
        let mut selector = ready(many());
        let metrics = frame_metrics(&selector);
        let (_, mut items) = selector.visible_rows(metrics).unwrap();
        let number = items[0].target.number;
        items.truncate(1);
        items[0].changes = Some(Changes {
            additions: 999,
            deletions: 0,
        });
        selector.receive(Message::Details(0, Ok(items.clone())), metrics);
        let list = selector.listing.rows().unwrap();
        assert_eq!(list.len(), 40);
        assert_eq!(
            list.items
                .iter()
                .find(|item| item.target.number == number)
                .unwrap()
                .changes
                .unwrap()
                .additions,
            999
        );
        assert_eq!(list.items[1].changes.unwrap().additions, 12);
        selector.refresh();
        assert!(selector.visible_rows(metrics).is_none());
        selector.receive(Message::Listed(1, Ok(many())), metrics);
        selector.receive(Message::Details(0, Ok(items)), metrics);
        assert_eq!(
            selector.listing.rows().unwrap().items[0]
                .changes
                .unwrap()
                .additions,
            12
        );
        assert!(selector.visible_rows(metrics).is_some());
    }

    #[test]
    fn refresh_failure_leaves_the_dashboard_usable_and_retry_can_empty_it() {
        let mut selector = ready(many());
        let metrics = frame_metrics(&selector);
        let Effect::FetchListing(generation) = selector.refresh() else {
            panic!("expected listing");
        };
        selector.receive(
            Message::Listed(generation, Err("offline".into())),
            metrics,
        );
        assert_eq!(selector.listing.len(), 40);
        assert!(selector.status.contains("offline"));
        let Effect::FetchListing(generation) = selector.refresh() else {
            panic!("expected listing");
        };
        selector.receive(
            Message::Listed(
                generation,
                Ok(list(PullRequestListScope::User, vec![])),
            ),
            metrics,
        );
        assert!(selector.target().is_none());
        assert!(selector.status.is_empty());
    }

    #[test]
    fn refreshing_an_overview_rejects_its_previous_response() {
        let mut selector = ready(many());
        let metrics = frame_metrics(&selector);
        let Some(Effect::FetchOverview(first, target)) =
            selector.apply(&Action::OpenOverview, metrics)
        else {
            panic!("expected overview");
        };
        let Effect::FetchOverview(latest, _) = selector.refresh() else {
            panic!("expected overview refresh");
        };
        selector.receive(
            Message::Overview(first, target.clone(), Err("stale".into())),
            metrics,
        );
        assert!(matches!(
            selector.panel.as_ref().unwrap().state,
            PanelState::Loading
        ));
        selector.receive(
            Message::Overview(latest, target, Err("current".into())),
            metrics,
        );
        assert!(
            matches!(&selector.panel.as_ref().unwrap().state, PanelState::Failed(error) if error.contains("current"))
        );
    }

    fn many() -> PullRequestList {
        list(
            PullRequestListScope::User,
            (1..=40)
                .map(|number| {
                    pull(
                        number,
                        &format!("Change {number}"),
                        ReviewStatus::Approved,
                    )
                })
                .collect(),
        )
    }

    fn press(selector: &mut Selector, chord: &str) {
        for character in chord.chars() {
            press_key(selector, KeyCode::Char(character), Modifiers::NONE);
        }
    }

    fn press_key(selector: &mut Selector, code: KeyCode, modifiers: Modifiers) {
        selector.press(KeyEvent::new(code, modifiers), frame_metrics(selector));
    }

    fn render(pull_requests: PullRequestList) -> String {
        render_selector(&ready(pull_requests))
    }

    fn render_selector(selector: &Selector) -> String {
        let mut terminal =
            Terminal::new(TestBackend::new(FRAME.width, FRAME.height)).unwrap();
        terminal
            .draw(|frame| {
                draw(frame, selector, Theme::dark());
            })
            .unwrap();

        terminal.backend().to_string()
    }

    const FRAME: Rect = Rect {
        x: 0,
        y: 0,
        width: 110,
        height: 20,
    };

    fn frame_metrics(selector: &Selector) -> Metrics {
        metrics(FRAME, selector, Theme::dark())
    }

    #[test]
    fn dashboard_uses_the_full_frame_and_shows_every_review_status() {
        let pull_requests = list(
            PullRequestListScope::User,
            vec![
                pull(1, "Draft", ReviewStatus::Draft),
                pull(2, "Needs work", ReviewStatus::ChangesRequested),
                pull(3, "Needs review", ReviewStatus::ReviewRequired),
                pull(4, "Ready", ReviewStatus::Approved),
                pull(5, "Pending", ReviewStatus::NoDecision),
            ],
        );
        let rendered = render(pull_requests);

        assert!(rendered.contains("open pull requests · 5"));
        assert!(rendered.contains("STATUS"));
        assert_eq!(rendered.matches("NEEDS REVIEW").count(), 2);
        assert!(rendered.contains("REPOSITORY"));
        assert!(rendered.contains("AUTHOR"));
        assert!(rendered.contains("alice"));
        assert!(rendered.contains("DRAFT"));
        assert!(rendered.contains("CHANGES REQUESTED"));
        assert!(rendered.contains("APPROVED"));
        assert!(rendered.contains("owner/repo"));
    }

    #[test]
    fn the_listing_shows_churn_without_opening_the_overview() {
        let rendered = render(list(
            PullRequestListScope::Repository,
            vec![pull(1, "Ready", ReviewStatus::Approved)],
        ));

        assert!(rendered.contains("DIFF"), "{rendered}");
        assert!(rendered.contains("+12 \u{2212}3"), "{rendered}");
    }

    #[test]
    fn repository_dashboard_omits_the_redundant_repository_column() {
        let pull_requests = list(
            PullRequestListScope::Repository,
            vec![pull(42, "Local change", ReviewStatus::Approved)],
        );
        let rendered = render(pull_requests);

        assert!(!rendered.contains("REPOSITORY"));
        assert!(rendered.contains("Local change"));
    }

    #[test]
    fn requests_of_the_reader_lead_the_listing_under_headings() {
        let rows = [
            (ReviewRequest::Others, ReviewStatus::ReviewRequired),
            (
                ReviewRequest::Teams(vec!["tech-leads".into()]),
                ReviewStatus::Approved,
            ),
            (ReviewRequest::Viewer, ReviewStatus::ReviewRequired),
            (ReviewRequest::Viewer, ReviewStatus::Draft),
            (
                ReviewRequest::Teams(vec![
                    "full-stack".into(),
                    "tech-leads".into(),
                ]),
                ReviewStatus::Approved,
            ),
        ];
        let items = rows
            .into_iter()
            .zip(1..)
            .map(|((request, status), number)| PullRequestListItem {
                review_request: Some(request),
                ..pull(number, "Change", status)
            })
            .collect();

        let selector = ready(list(PullRequestListScope::Repository, items));
        let order: Vec<u32> = selector
            .listing
            .rows()
            .unwrap()
            .items
            .iter()
            .map(|item| item.target.number)
            .collect();
        assert_eq!(order, [3, 2, 5, 1, 4]);

        let screen = render_selector(&selector);
        let headings: Vec<_> =
            ["you · 1", "full-stack, tech-leads · 2", "others · 2"]
                .iter()
                .map(|heading| screen.find(heading).expect(heading))
                .collect();
        assert!(headings.is_sorted());
    }

    #[test]
    fn a_listing_that_asks_nothing_of_the_reader_stays_flat() {
        let items = [ReviewStatus::ReviewRequired, ReviewStatus::Draft]
            .into_iter()
            .zip(1..)
            .map(|(status, number)| PullRequestListItem {
                review_request: Some(ReviewRequest::Others),
                ..pull(number, "Change", status)
            })
            .collect();

        let selector = ready(list(PullRequestListScope::Repository, items));

        assert!(!render_selector(&selector).contains("others ·"));
    }

    #[test]
    fn a_failed_listing_stays_on_screen() {
        let mut selector = Selector::new();
        let metrics = frame_metrics(&selector);
        selector.receive(
            Message::Listed(0, Err("gh pr list failed".into())),
            metrics,
        );

        assert!(
            render_selector(&selector).contains("error: gh pr list failed")
        );
    }

    /// The whole point of the shared keymap: a count means here what it means
    /// in the diff.
    #[test]
    fn a_count_jumps_to_the_row_it_names() {
        let mut selector = ready(many());

        press(&mut selector, "12G");
        assert_eq!(selector.cursor.index, 11);

        press(&mut selector, "gg");
        assert_eq!(selector.cursor.index, 0);

        press(&mut selector, "3j");
        assert_eq!(selector.cursor.index, 3);

        press(&mut selector, "G");
        assert_eq!(selector.cursor.index, 39);
    }

    #[test]
    fn a_half_page_scroll_moves_by_the_viewport() {
        let mut selector = ready(many());

        press_key(&mut selector, KeyCode::Char('d'), Modifiers::CONTROL);
        assert_eq!(selector.cursor.index, 7);

        press_key(&mut selector, KeyCode::Char('u'), Modifiers::CONTROL);
        assert_eq!(selector.cursor.index, 0);
    }

    #[test]
    /// The point of a filter: the list narrows on the keystroke, not on the
    /// `<CR>` that ends the line.
    fn the_list_narrows_as_the_filter_is_typed() {
        let mut selector = ready(many());

        press(&mut selector, "/");
        assert_eq!(selector.visible.len(), 40);

        press(&mut selector, "Change 3");
        assert_eq!(selector.visible.len(), 11);
        assert_eq!(selector.target().map(|target| target.number), Some(3));

        press_key(&mut selector, KeyCode::Backspace, Modifiers::NONE);
        assert_eq!(selector.visible.len(), 40);
    }

    /// Cancelling puts back both the list and the row it was opened on.
    #[test]
    fn cancelling_the_filter_restores_the_row_it_opened_on() {
        let mut selector = ready(many());

        press(&mut selector, "7G");
        press(&mut selector, "/");
        press(&mut selector, "Change 12");
        press_key(&mut selector, KeyCode::Escape, Modifiers::NONE);

        assert_eq!(selector.mode, Mode::Normal);
        assert_eq!(selector.visible.len(), 40);
        assert_eq!(selector.target().map(|target| target.number), Some(7));
    }

    /// Motions count the rows on screen, not the ones the filter hid.
    #[test]
    fn motions_walk_the_narrowed_list() {
        let mut selector = ready(many());

        press(&mut selector, "/");
        press(&mut selector, "Change 1");
        press_key(&mut selector, KeyCode::Enter, Modifiers::NONE);
        press(&mut selector, "G");

        assert_eq!(selector.target().map(|target| target.number), Some(19));
    }

    #[test]
    fn a_filter_that_matches_nothing_says_so() {
        let mut selector = ready(many());

        press(&mut selector, "/");
        press(&mut selector, "nothing here");

        assert!(selector.visible.is_empty());
        assert!(selector.target().is_none());
        assert!(render_selector(&selector).contains("nothing matches"));
    }

    #[test]
    fn the_bar_carries_the_mode_the_position_and_the_keys() {
        let mut selector = ready(many());
        press(&mut selector, "3G");
        let rendered = render_selector(&selector);

        assert!(rendered.contains("NORMAL"));
        assert!(rendered.contains("3/40"));
        assert!(rendered.contains("K overview"));

        press(&mut selector, "/");
        press(&mut selector, "Change 2");
        let filtering = render_selector(&selector);

        assert!(filtering.contains("FILTER"));
        assert!(filtering.contains("/Change 2"));
        assert!(filtering.contains("1/11 of 40"));
        assert!(filtering.contains("esc cancel"));
    }

    /// `K` is the panel's key both ways, the way `o` is on the review surface.
    #[test]
    fn the_summary_panel_opens_on_the_row_under_the_cursor() {
        let mut selector = ready(many());

        press(&mut selector, "5G");
        let Some(Effect::FetchOverview(_, asked)) =
            selector.apply(&Action::OpenOverview, frame_metrics(&selector))
        else {
            panic!("K did not request a summary");
        };

        assert_eq!(asked.number, 5);
        assert_eq!(selector.mode, Mode::Overview);
        assert!(render_selector(&selector).contains("loading overview"));

        press(&mut selector, "K");
        assert!(selector.panel.is_none());
        assert_eq!(selector.mode, Mode::Normal);
    }

    fn summary() -> model::Summary {
        model::Summary {
            review_status: model::ReviewStatus::NoDecision,
            required_approvals: None,
            code_owners: Vec::new(),
            author: "tale".into(),
            base_ref: "main".into(),
            head_ref: "rows".into(),
            additions: 120,
            deletions: 34,
            changed_files: 7,
            updated_on: "2026-08-20".into(),
            comments: 3,
            checks: vec![
                model::Check {
                    name: "clippy".into(),
                    state: model::CheckState::Failed,
                },
                model::Check {
                    name: "build".into(),
                    state: model::CheckState::Passed,
                },
            ],
            reviewers: vec![
                model::Reviewer {
                    name: "bob".into(),
                    is_team: false,
                    verdict: model::Verdict::ChangesRequested,
                },
                model::Reviewer {
                    name: "owner/backend".into(),
                    is_team: true,
                    verdict: model::Verdict::Waiting,
                },
            ],
            threads: model::Threads {
                unresolved: 4,
                total: 11,
                is_truncated: false,
            },
        }
    }

    fn overview_ready(selector: &mut Selector) {
        let Some(Effect::FetchOverview(generation, target)) =
            selector.apply(&Action::OpenOverview, frame_metrics(selector))
        else {
            panic!("K did not request a summary");
        };
        let overview = PullRequestOverview {
            summary: summary(),
            body: "Why this change exists.".into(),
            discussion: vec![model::Comment {
                id: "IC_1".into(),
                reply_target: None,
                author: "alice".into(),
                body: "ship it".into(),
                created_at: "2026-09-03T10:00:00Z".into(),
                is_pending: false,
                review: None,
            }],
            reviews: Vec::new(),
        };
        selector.receive(
            Message::Overview(generation, target, Ok(Box::new(overview))),
            frame_metrics(selector),
        );
    }

    /// The fold is what the cursor is on, so `<CR>` opens it there and the
    /// hints say so.
    #[test]
    fn the_checks_open_from_the_row_the_cursor_is_on() {
        let mut selector = ready(many());
        overview_ready(&mut selector);

        press(&mut selector, "7G");
        let metrics = frame_metrics(&selector);
        assert!(selector.is_on_fold(metrics.width, metrics.theme));

        press_key(&mut selector, KeyCode::Enter, Modifiers::NONE);
        assert!(!selector.is_done);

        let rendered = render_selector(&selector);

        assert!(rendered.contains("clippy"));
        assert!(rendered.contains("build"));
        assert!(rendered.contains("↵ toggle"));
    }

    /// The cursor cannot wander off the pull request the panel is pinned to,
    /// so motions scroll the panel while it is open.
    #[test]
    fn motions_scroll_the_panel_rather_than_the_list() {
        let mut selector = ready(many());
        overview_ready(&mut selector);
        let row = selector.cursor.index;

        press(&mut selector, "3j");

        assert_eq!(selector.cursor.index, row);
        assert_eq!(
            selector.panel.as_ref().map(|panel| panel.cursor.index),
            Some(3)
        );
    }

    #[test]
    fn enter_opens_the_pull_request_under_the_cursor() {
        let mut selector = ready(many());

        press(&mut selector, "7G");
        press_key(&mut selector, KeyCode::Enter, Modifiers::NONE);

        assert!(selector.is_done);
        assert_eq!(selector.chosen.map(|target| target.number), Some(7));
    }

    #[test]
    fn gx_opens_the_selected_pull_request_in_the_browser() {
        let mut selector = ready(many());

        press_key(&mut selector, KeyCode::Char('g'), Modifiers::NONE);
        let effect = selector.press(
            KeyEvent::new(KeyCode::Char('x'), Modifiers::NONE),
            frame_metrics(&selector),
        );

        let Some(Effect::Open(target)) = effect else {
            panic!("gx did not produce a browser action");
        };
        assert_eq!(target.repo.slug(), "owner/repo");
        assert_eq!(target.number, 1);
    }

    #[test]
    fn gy_copies_the_selected_pull_request() {
        let mut selector = ready(many());

        press(&mut selector, "3G");
        press_key(&mut selector, KeyCode::Char('g'), Modifiers::NONE);
        let effect = selector.press(
            KeyEvent::new(KeyCode::Char('y'), Modifiers::NONE),
            frame_metrics(&selector),
        );

        let Some(Effect::Copy(target)) = effect else {
            panic!("gy did not produce a copy");
        };
        assert_eq!(target.number, 3);
    }

    #[test]
    fn returning_from_a_review_keeps_the_selected_row() {
        let mut selector = ready(many());

        press(&mut selector, "7G");
        press_key(&mut selector, KeyCode::Enter, Modifiers::NONE);
        selector.resume();

        assert!(!selector.is_done);
        assert_eq!(selector.target().map(|target| target.number), Some(7));
    }

    #[test]
    fn escape_clears_the_filter_but_only_q_quits() {
        let mut selector = ready(many());

        press(&mut selector, "/");
        press(&mut selector, "Change 3");
        press_key(&mut selector, KeyCode::Enter, Modifiers::NONE);

        press_key(&mut selector, KeyCode::Escape, Modifiers::NONE);
        assert!(!selector.is_done);
        assert!(selector.filter.is_empty());
        assert_eq!(selector.visible.len(), 40);

        press_key(&mut selector, KeyCode::Escape, Modifiers::NONE);
        assert!(!selector.is_done);
        assert_eq!(selector.status, "press q to quit");

        press(&mut selector, "q");
        assert!(selector.is_done);
    }
}
