pub mod conversation;
pub mod rows;
pub mod tree;

use crate::app::View as AppView;
use crate::app::keymap::Reference;
use crate::app::mode::Mode;
use crate::app::search::Query;
use crate::app::{CommitsState, SummaryState, Tab};
use crate::commits;
use crate::expand::Gap;
use crate::overview;
use crate::renderer::{Theme, choices};
use crate::text::measure::truncate;
use crate::ui::SPINNER;
use ratatui::layout::{Constraint, Direction, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use rows::{Rows, View as RowView};
use std::sync::Arc;
use tree::Tree;

/// Narrowest the diff is allowed to get before the tree stops taking room.
const MIN_DIFF_WIDTH: u16 = 20;

/// Past this the conversation's lines get too long to read comfortably.
const MAX_CONVERSATION_WIDTH: u16 = 100;
/// The conversation keeps at least this much before the sidebar gives way.
const MIN_CONVERSATION_WIDTH: u16 = 60;
const SIDEBAR_WIDTH: u16 = 32;
const SIDEBAR_GAP: u16 = 2;

/// This represents the app's layout as a function of its state. It computes
/// details which are passed to the renderer, cleanly bridging the app state and
/// the UI without ugly concern mixing.
pub struct Layout {
    pub header: Rect,
    /// No height until there is a pull request to have tabs.
    pub tabs: Rect,
    pub body: Rect,
    pub status: Rect,
    /// The tree's outer area, border included. Absent while the tree is hidden.
    pub files_pane: Option<Rect>,
    /// The tree's scrolling list, below the filter prompt when one is open.
    pub files_list: Option<Rect>,
    /// The single row the filter query is typed on, when one is open.
    pub files_prompt: Option<Rect>,
    /// The diff's outer area, including the rule its title sits on.
    pub diff_pane: Rect,
    pub diff: Rect,
    /// The summary beside the conversation, when there is room for it.
    pub sidebar: Option<Rect>,
    /// The comment composer, docked below the diff while one is open.
    pub composer: Option<Rect>,
    /// The submit form, docked in the same place.
    pub submit: Option<Rect>,
    /// The panel being read, while one is open. It floats over the panes
    /// rather than docking: it is read, not typed into, so nothing under it
    /// has to stay visible.
    pub overlay: Option<Overlay>,
    pub rows: Rows,
    /// The conversation tab, while it is the one open.
    pub conversation: Option<Arc<conversation::Rows>>,
    pub files: Tree,
    /// The runs of the open file its patch left out, which the hunk headers
    /// standing for them are drawn from.
    pub gaps: Vec<Gap>,
}

impl Layout {
    pub fn compute(area: Rect, app: AppView<'_>) -> Self {
        let panes = split(
            area,
            Direction::Vertical,
            [
                Constraint::Length(1),
                Constraint::Length(u16::from(app.pr.is_some())),
                Constraint::Min(1),
                Constraint::Length(1),
            ],
        );
        let (header, tabs, body, status) =
            (panes[0], panes[1], panes[2], panes[3]);

        let is_conversation = app.tab() == Tab::Conversation;
        let (files_pane, diff_pane) =
            if app.is_files_visible && !is_conversation {
                let columns = split(
                    body,
                    Direction::Horizontal,
                    [
                        Constraint::Length(files_width(body.width)),
                        Constraint::Min(MIN_DIFF_WIDTH),
                    ],
                );
                (Some(columns[0]), columns[1])
            } else {
                (None, body)
            };
        let (diff_pane, sidebar) = if is_conversation {
            conversation_panes(body)
        } else {
            (diff_pane, None)
        };

        // Both panes carry their title on a top border, so a row of each goes
        // to chrome before any content is placed. The tree also carries the
        // rule between the two panes, and its list used to be measured wide
        // enough to paint over it.
        let files_inner = files_pane.map(|pane| Rect {
            width: pane.width.saturating_sub(1),
            ..inside(pane)
        });
        let has_prompt = app.file_filter.is_some();
        let files_prompt = files_inner
            .filter(|inner| has_prompt && inner.height > 0)
            .map(|inner| Rect { height: 1, ..inner });
        let files_list = files_inner.map(|inner| match files_prompt {
            Some(_) => inside(inner),
            None => inner,
        });
        let (diff, composer, submit) = dock(inside(diff_pane), app);
        let gaps = app.gaps();

        Self {
            header,
            tabs,
            body,
            status,
            files_pane,
            files_list,
            files_prompt,
            diff_pane,
            diff,
            sidebar,
            composer,
            submit,
            overlay: build_overlay(app, body),
            rows: build_rows(app, diff, &gaps),
            conversation: is_conversation
                .then(|| build_conversation(app, diff)),
            gaps,
            files: build_tree(
                app,
                files_list.map_or(0, |list| list.height as usize),
            ),
        }
    }

    pub const fn diff_viewport(&self) -> usize {
        self.diff.height as usize
    }

    pub fn conversation_len(&self) -> usize {
        self.conversation.as_ref().map_or(0, |rows| rows.len())
    }

    /// The conversation as the next frame will draw it, after a fold.
    pub fn rebuild_conversation(
        &self,
        app: AppView<'_>,
    ) -> Arc<conversation::Rows> {
        build_conversation(app, self.diff)
    }

    /// The row list the next frame will draw, for a keystroke that has moved
    /// the ground under this one. Opening another file or unfolding a card
    /// changes the list, and a scroll measured against the drawn one lands
    /// nowhere near what the reader asked for.
    pub fn rebuild_rows(&self, app: AppView<'_>) -> Rows {
        build_rows(app, self.diff, &app.gaps())
    }

    pub fn files_viewport(&self) -> usize {
        self.files_list.map_or(0, |list| list.height as usize)
    }

    /// The rows the diff keeps once an editor docks under it.
    ///
    /// Whatever opens an editor runs against the layout from before it existed,
    /// so it has to pull the cursor into what will be left rather than what is
    /// there now. Measured against the taller of the two editors, which is
    /// visible for either and needs no guess about which is opening.
    pub const fn viewport_once_docked(&self) -> usize {
        self.diff_viewport().saturating_sub(SUBMIT_HEIGHT as usize)
    }

    /// The rows the open panel can be scrolled by, which is however much of it
    /// does not fit.
    pub fn overlay_viewport(&self) -> usize {
        self.overlay
            .as_ref()
            .map_or(0, |overlay| overlay.inner.height as usize)
    }

    pub fn overlay_len(&self) -> usize {
        self.overlay
            .as_ref()
            .map_or(0, |overlay| overlay.content.len())
    }
}

/// A panel floating over the panes, laid out: where it sits and what it says.
pub struct Overlay {
    /// The bordered box, for the frame to clear and paint.
    pub area: Rect,
    /// What is left inside the border, which is what scrolls.
    pub inner: Rect,
    pub title: &'static str,
    pub content: Content,
}

/// What an open panel is showing.
///
/// The reference stays descriptors, since its columns are budgeted against the
/// width as it is painted. The overview is prose, and prose wraps to a width,
/// which is settled here.
pub enum Content {
    Keys(Vec<Reference>),
    Overview(overview::Rows),
    Commits(commits::Rows),
    Themes(Vec<Line<'static>>),
}

impl Content {
    const fn len(&self) -> usize {
        match self {
            Self::Keys(lines) => lines.len(),
            Self::Overview(rows) => rows.len(),
            Self::Commits(rows) => rows.len(),
            Self::Themes(lines) => lines.len(),
        }
    }

    /// One row as plain text, which is what a query is tested against. The
    /// reference's columns join into one line so a query can run over the chord
    /// and what it does at once.
    fn row_text(&self, index: usize) -> Option<String> {
        match self {
            Self::Keys(entries) => {
                entries.get(index).map(|entry| match entry {
                    Reference::Heading(title) => (*title).to_owned(),
                    Reference::Entry {
                        keys,
                        name,
                        summary,
                    } => format!("{keys} {name} {summary}"),
                })
            }
            Self::Overview(rows) => {
                rows.lines.get(index).map(ToString::to_string)
            }
            Self::Commits(rows) => {
                rows.lines.get(index).map(ToString::to_string)
            }
            Self::Themes(_) => {
                choices().get(index).map(|choice| choice.name.to_owned())
            }
        }
    }
}

impl Overlay {
    /// The rows a query hits, in reading order, which is what `n` steps
    /// through.
    pub fn matches(&self, query: Query<'_>) -> Vec<usize> {
        (0..self.content.len())
            .filter(|index| {
                self.content
                    .row_text(*index)
                    .is_some_and(|text| query.is_match(&text))
            })
            .collect()
    }
}

/// Widest a panel gets before it stops using the whole terminal.
const OVERLAY_WIDTH: u16 = 80;

/// Rows of chrome around a panel: two borders, and a row of margin above and
/// below so it reads as a panel rather than as a second pane.
const OVERLAY_MARGIN: u16 = 2;

pub(crate) fn panel_area(area: Rect) -> Rect {
    let width = OVERLAY_WIDTH.min(area.width);
    let height = area.height.saturating_sub(OVERLAY_MARGIN * 2).max(3);

    Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    }
}

/// Widest the theme list gets. It sits at the side so the diff it recolors
/// stays in view.
const THEME_PANEL_WIDTH: u16 = 40;

pub(crate) fn theme_panel_area(area: Rect) -> Rect {
    let width = THEME_PANEL_WIDTH.min(area.width);

    Rect {
        x: area.x + area.width - width,
        width,
        ..panel_area(area)
    }
}

pub(crate) const fn panel_inner(area: Rect) -> Rect {
    Rect {
        x: area.x + 2,
        y: area.y + 2,
        width: area.width.saturating_sub(4),
        height: area.height.saturating_sub(4),
    }
}

fn build_overlay(app: AppView<'_>, body: Rect) -> Option<Overlay> {
    let mode = app.overlay_mode()?;

    let area = if mode == Mode::Themes {
        theme_panel_area(body)
    } else {
        panel_area(body)
    };
    let inner = panel_inner(area);

    let (title, content) = match mode {
        Mode::Help => (" keys ", Content::Keys(app.keymap().reference())),
        Mode::Commits => (
            " commits ",
            Content::Commits(build_commits(app, inner.width)),
        ),
        Mode::Themes => (
            " themes ",
            Content::Themes(theme_rows(app.theme(), inner.width)),
        ),
        _ => (
            " overview ",
            Content::Overview(build_overview(app, inner.width)),
        ),
    };

    Some(Overlay {
        area,
        inner,
        title,
        content,
    })
}

fn build_overview(app: AppView<'_>, width: u16) -> overview::Rows {
    match app.summary {
        SummaryState::Ready(summary) => overview::build(
            summary,
            app.pr.map_or("", |pr| pr.body.as_str()),
            app.discussion,
            app.reviews(),
            app.overview_folds,
            width as usize,
            app.theme(),
        ),
        SummaryState::Failed(error) => overview::Rows {
            lines: vec![Line::styled(
                format!("error: {error}"),
                Style::default().fg(app.theme().danger),
            )],
            folds: vec![None],
        },
        SummaryState::Absent | SummaryState::Loading => overview::Rows {
            lines: vec![Line::from(vec![
                Span::styled(
                    SPINNER[app.loading_frame % SPINNER.len()],
                    Style::default().fg(app.theme().accent),
                ),
                Span::styled(
                    "  loading overview",
                    Style::default().fg(app.theme().dim),
                ),
            ])],
            folds: vec![None],
        },
    }
}

fn build_commits(app: AppView<'_>, width: u16) -> commits::Rows {
    let theme = app.theme();
    let line = match app.commits() {
        CommitsState::Ready(log) => {
            return commits::build(
                log,
                app.pick(),
                app.commit_span(),
                width as usize,
                theme,
            );
        }
        CommitsState::Failed(error) => Line::styled(
            format!("error: {error}"),
            Style::default().fg(theme.danger),
        ),
        CommitsState::Absent | CommitsState::Loading => Line::from(vec![
            Span::styled(
                SPINNER[app.loading_frame % SPINNER.len()],
                Style::default().fg(theme.accent),
            ),
            Span::styled("  loading commits", Style::default().fg(theme.dim)),
        ]),
    };

    commits::Rows {
        lines: vec![line],
        entries: vec![None],
    }
}

/// One row per theme `:theme` offers, its name and what it is made for.
pub(crate) fn theme_rows(theme: Theme, width: u16) -> Vec<Line<'static>> {
    choices()
        .iter()
        .map(|choice| {
            let room = (width as usize).saturating_sub(choice.note.len() + 1);
            Line::from(vec![
                Span::styled(
                    format!("{:room$} ", truncate(choice.name, room)),
                    Style::default().fg(theme.code),
                ),
                Span::styled(choice.note, Style::default().fg(theme.dim)),
            ])
        })
        .collect()
}

/// Rows the composer takes, which is also the submit form's editor budget.
const COMPOSER_HEIGHT: u16 = 10;

/// The submit form adds a verdict row and the rule under it.
const SUBMIT_HEIGHT: u16 = COMPOSER_HEIGHT + 2;

/// Splits the diff so an open editor sits below it rather than over it.
///
/// Taking the rows instead of floating on them is what keeps the line being
/// commented on visible: the diff viewport shrinks, so the cursor scrolls into
/// what is left of it. Only one editor is ever open, and the submit form wins if
/// both somehow are.
fn dock(diff: Rect, app: AppView<'_>) -> (Rect, Option<Rect>, Option<Rect>) {
    let wanted = if app.submission.is_some() {
        SUBMIT_HEIGHT
    } else if app.composer.is_some() {
        COMPOSER_HEIGHT
    } else {
        return (diff, None, None);
    };

    let rows = split(
        diff,
        Direction::Vertical,
        [
            Constraint::Min(0),
            Constraint::Length(wanted.min(diff.height)),
        ],
    );

    if app.submission.is_some() {
        (rows[0], None, Some(rows[1]))
    } else {
        (rows[0], Some(rows[1]), None)
    }
}

/// The file tree, scrolled to wherever the cursor is resting.
fn build_tree(app: AppView<'_>, height: usize) -> Tree {
    let (threads, unresolved): (Vec<usize>, Vec<usize>) = (0..app.files.len())
        .filter_map(|index| app.tree_row(index))
        .map(|row| (row.threads, row.unresolved))
        .unzip();

    let mut tree = Tree::build(
        app.files,
        &app.filtered_file_indices(),
        app.collapsed(),
        app.file_filter.is_some(),
        &threads,
        &unresolved,
    );

    let cursor = app.tree_directory().map_or_else(
        || tree.row_of(app.selected_file),
        |path| tree.row_of_directory(path),
    );
    tree.focus(cursor.unwrap_or(0), height);

    tree
}

/// The conversation in a column of readable width, with the sidebar to its
/// right, the pair centred in whatever the body leaves over.
fn conversation_panes(body: Rect) -> (Rect, Option<Rect>) {
    let has_sidebar =
        body.width >= MIN_CONVERSATION_WIDTH + SIDEBAR_GAP + SIDEBAR_WIDTH;
    let sidebar_width = if has_sidebar {
        SIDEBAR_GAP + SIDEBAR_WIDTH
    } else {
        0
    };
    let column = (body.width - sidebar_width).min(MAX_CONVERSATION_WIDTH);
    let left = body.x + (body.width - column - sidebar_width) / 2;

    let pane = Rect {
        x: left,
        width: column,
        ..body
    };
    let sidebar = has_sidebar.then(|| Rect {
        x: left + column + SIDEBAR_GAP,
        width: SIDEBAR_WIDTH,
        ..body
    });
    (pane, sidebar)
}

fn build_conversation(app: AppView<'_>, area: Rect) -> Arc<conversation::Rows> {
    let Some(pr) = app.pr else {
        return Arc::default();
    };

    app.conversation_cache().get_or_build(&conversation::View {
        pr,
        discussion: app.discussion,
        reviews: app.reviews(),
        threads: app.pr_threads().collect(),
        closed: app.conversation_closed(),
        folds: app.focus().folds,
        width: area.width as usize,
        theme: app.theme(),
    })
}

fn build_rows(app: AppView<'_>, diff: Rect, gaps: &[Gap]) -> Rows {
    let Some(open) = app.open() else {
        return Rows::empty();
    };

    Rows::build(
        open.patch,
        open.threads,
        RowView {
            folds: app.focus().folds,
            width: diff.width as usize,
            theme: app.theme(),
            drafts: &open.drafts,
            gaps,
        },
    )
}

fn split<const N: usize>(
    area: Rect,
    direction: Direction,
    constraints: [Constraint; N],
) -> std::rc::Rc<[Rect]> {
    ratatui::layout::Layout::default()
        .direction(direction)
        .constraints(constraints)
        .split(area)
}

/// The area left after a pane's top border, or its prompt row.
const fn inside(area: Rect) -> Rect {
    Rect {
        y: area.y.saturating_add(1),
        height: area.height.saturating_sub(1),
        ..area
    }
}

/// Roughly a quarter of the terminal, clamped so the tree neither crowds the
/// diff on a narrow window nor sprawls on a wide one.
fn files_width(total: u16) -> u16 {
    (total / 4)
        .clamp(22, 34)
        .min(total.saturating_sub(MIN_DIFF_WIDTH))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tree_never_starves_the_diff() {
        assert_eq!(files_width(120), 30);
        // Wide terminals cap the tree rather than letting it sprawl.
        assert_eq!(files_width(400), 34);
        // Narrow ones give the diff its floor first.
        assert_eq!(files_width(40), 20);
    }
}
