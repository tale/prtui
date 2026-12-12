use super::draft::Draft;
use super::editor::CommentEditor;
use super::keymap::Keymap;
use super::mode::{Mode, Selection};
use super::review::Submission;
use super::{
    App, Card, CommitsState, Composer, Focus, OpenFile, Pane, SummaryState,
    Tab, TreeRow,
};
use crate::commits::Pick;
use crate::expand::Gap;
use crate::layout::Layout;
use crate::layout::conversation;
use crate::overview::FoldState;
use crate::renderer::Theme;
use crate::vim::Cursor;
use prtui_core::{ChangedFile, Comment, PullRequest, Review, ReviewThread};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Immutable application state consumed by layout and rendering.
///
/// Every collection is borrowed from [`App`]; creating this value allocates
/// and clones nothing.
#[derive(Clone, Copy)]
pub struct View<'a> {
    app: &'a App,
    pub pr: Option<&'a PullRequest>,
    pub files: &'a [Arc<ChangedFile>],
    pub threads_by_path: &'a HashMap<Arc<str>, Vec<ReviewThread>>,
    pub drafts: &'a [Draft],
    pub mode: Mode,
    pub selection: Option<Selection>,
    pub composer: Option<&'a Composer>,
    pub submission: Option<&'a Submission>,
    pub file_filter: Option<&'a CommentEditor>,
    pub search: Option<&'a CommentEditor>,
    pub command_line: Option<&'a CommentEditor>,
    pub selected_file: usize,
    pub cursor: usize,
    pub focused_card: Option<&'a Card>,
    pub card_line: usize,
    pub diff_scroll: usize,
    pub pane: Pane,
    pub is_files_visible: bool,
    pub discussion: &'a [Comment],
    pub status: &'a str,
    pub loading_frame: usize,
    pub in_flight: usize,
    pub overlay: Cursor,
    pub(crate) summary: &'a SummaryState,
    pub(crate) overview_folds: &'a FoldState,
}

impl<'a> View<'a> {
    pub(super) fn new(app: &'a App) -> Self {
        Self {
            app,
            pr: app.review.pr.as_ref(),
            files: app.shown_files(),
            threads_by_path: app.shown_threads(),
            drafts: &app.review.drafts,
            mode: app.navigation.mode,
            selection: app.navigation.selection,
            composer: app.prompts.composer.as_ref(),
            submission: app.prompts.submission.as_ref(),
            file_filter: app.prompts.file_filter.as_ref(),
            search: app.prompts.search.as_ref(),
            command_line: app.prompts.command_line.as_ref(),
            selected_file: app.navigation.selected_file,
            cursor: app.navigation.cursor,
            focused_card: app.navigation.focused_card.as_ref(),
            card_line: app.navigation.card_line,
            diff_scroll: app.navigation.diff_scroll,
            pane: app.navigation.pane,
            is_files_visible: app.navigation.is_files_visible,
            discussion: &app.review.discussion,
            status: &app.runtime.status,
            loading_frame: app.runtime.loading_frame,
            in_flight: app.runtime.in_flight,
            overlay: app.navigation.overlay,
            summary: &app.review.summary,
            overview_folds: &app.navigation.overview_folds,
        }
    }

    pub const fn commits(self) -> &'a CommitsState {
        &self.app.review.commits
    }

    pub const fn pick(self) -> &'a Pick {
        &self.app.review.pick
    }

    /// What the header names the diff by while it shows less than all of it.
    pub fn scope_label(self) -> Option<&'a str> {
        self.app.scope_label()
    }

    pub fn reviews(self) -> &'a [Review] {
        &self.app.review.reviews
    }

    pub const fn tab(self) -> Tab {
        self.app.navigation.tab
    }

    pub const fn conversation_cursor(self) -> Cursor {
        self.app.navigation.conversation
    }

    pub(crate) const fn conversation_closed(self) -> &'a HashSet<Arc<str>> {
        &self.app.navigation.conversation_closed
    }

    pub(crate) const fn conversation_cache(self) -> &'a conversation::Cache {
        &self.app.conversation_cache
    }

    /// Every thread on the pull request, whatever commits the diff shows.
    pub fn pr_threads(self) -> impl Iterator<Item = &'a ReviewThread> {
        self.app.review.threads_by_path.values().flatten()
    }

    pub fn commit_span(self) -> Option<(usize, usize)> {
        self.app.commit_span()
    }

    pub fn is_picker(self) -> bool {
        self.app.is_picker()
    }

    pub fn local_root(self) -> Option<&'a str> {
        self.app.local_root.as_deref()
    }

    pub const fn theme(self) -> Theme {
        self.app.theme()
    }

    pub const fn keymap(self) -> &'a Keymap {
        self.app.keymap()
    }

    pub fn pending_hint(self) -> String {
        self.app.pending_hint()
    }

    pub const fn is_loading(self) -> bool {
        self.app.is_loading()
    }

    pub fn is_status_alarming(self) -> bool {
        self.app.is_status_alarming()
    }

    pub fn current_file(self) -> Option<&'a ChangedFile> {
        self.app.current_file()
    }

    pub const fn collapsed(self) -> &'a HashSet<Arc<str>> {
        self.app.collapsed()
    }

    pub fn tree_directory(self) -> Option<&'a str> {
        self.app.tree_directory()
    }

    pub fn tree_query(self) -> Option<super::search::Query<'a>> {
        self.app.tree_query()
    }

    pub const fn files_placeholder(self) -> &'static str {
        self.app.files_placeholder()
    }

    pub fn tree_row(self, index: usize) -> Option<TreeRow<'a>> {
        self.app.tree_row(index)
    }

    pub fn is_card_open(self, card: &Card) -> bool {
        self.app.is_card_open(card)
    }

    pub fn focus(self) -> Focus<'a> {
        self.app.focus()
    }

    pub fn open(self) -> Option<OpenFile<'a>> {
        self.app.open()
    }

    pub fn gaps(self) -> Vec<Gap> {
        self.app.gaps()
    }

    pub fn is_on_gap(self) -> bool {
        self.app.is_on_gap()
    }

    pub fn live_query(self) -> Option<super::search::Query<'a>> {
        self.app.live_query()
    }

    pub fn overlay_mode(self) -> Option<Mode> {
        self.app.overlay_mode()
    }

    pub fn is_searching_overlay(self) -> bool {
        self.app.is_searching_overlay()
    }

    pub fn overlay_match_row(self, layout: &Layout) -> Option<usize> {
        self.app.overlay_match_row(layout)
    }

    pub fn search_summary(self, layout: &Layout) -> (usize, usize) {
        self.app.search_summary(layout)
    }

    pub fn filtered_file_indices(self) -> Vec<usize> {
        self.app.filtered_file_indices()
    }

    pub fn focused_draft(self) -> Option<usize> {
        self.app.focused_draft()
    }
}
