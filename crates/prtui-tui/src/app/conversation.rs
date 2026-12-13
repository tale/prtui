use super::action::{Action, Threads};
use super::effect::Effect;
use super::link::{Errand, Link};
use super::{App, Card, SummaryState, Tab};
use crate::layout::Layout;
use crate::layout::conversation::Entry;
use std::sync::Arc;

impl App {
    pub(super) fn open_tab(&mut self, tab: Tab) {
        if tab != Tab::Files && self.review.pr.is_none() {
            self.runtime.status = "the pull request is still loading".into();
            return;
        }
        self.navigation.tab = tab;

        // The sidebar shows the summary, which nothing else asks for until the
        // overview opens.
        if tab == Tab::Conversation
            && matches!(
                self.review.summary,
                SummaryState::Absent | SummaryState::Failed(_)
            )
        {
            self.request_summary();
        }
    }

    pub(super) fn step_tab(&mut self, count: usize, is_back: bool) {
        let len = Tab::ALL.len();
        let Some(at) =
            Tab::ALL.iter().position(|&tab| tab == self.navigation.tab)
        else {
            return;
        };

        let step = count % len;
        let next = if is_back { at + len - step } else { at + step };
        self.open_tab(Tab::ALL[next % len]);
    }

    // Returns whether the tab took the action. The rest go through as they
    // would from the files tab.
    pub(super) fn apply_on_conversation(
        &mut self,
        action: &Action,
        layout: &Layout,
    ) -> bool {
        match *action {
            Action::Move(motion) => self.navigation.conversation.apply(
                motion,
                layout.conversation_len(),
                layout.diff_viewport(),
            ),
            Action::NextComment(count, _) => self.step_entry(1, count, layout),
            Action::PrevComment(count, _) => self.step_entry(-1, count, layout),
            Action::Activate => {
                if !self.toggle_details_here(layout) {
                    self.fold_entry(None, layout);
                }
            }
            Action::ToggleFold => self.fold_entry(None, layout),
            Action::OpenFold => self.fold_entry(Some(true), layout),
            Action::CloseFold => self.fold_entry(Some(false), layout),
            Action::OpenAllFolds => self.fold_all_entries(true, layout),
            Action::CloseAllFolds => self.fold_all_entries(false, layout),
            Action::OpenInBrowser => {
                let link = self.entry_link(layout);
                self.runtime.status = match &link {
                    Some(Link::Review(_)) => "opening the review",
                    Some(Link::PullRequest) | None => {
                        "opening the pull request"
                    }
                    Some(_) => "opening the comment",
                }
                .into();
                self.runtime.effects.push(Effect::Errand(Errand::Open(
                    link.unwrap_or(Link::PullRequest),
                )));
            }
            Action::YankLink => {
                let link = self.entry_link(layout).unwrap_or(Link::PullRequest);
                self.runtime.status = "yanked link".into();
                self.runtime
                    .effects
                    .push(Effect::Errand(Errand::Copy(link)));
            }
            Action::ToggleResolved => match self.thread_here(layout) {
                Some(id) => self.toggle_thread_resolved(id),
                None => self.runtime.status = "no thread here".into(),
            },
            Action::ShowInDiff => self.show_in_diff(layout),
            // Escape on the files tab drops whatever the diff holds, which is
            // out of sight from here.
            Action::Escape => {}
            Action::OpenTab(_)
            | Action::NextTab(_)
            | Action::PrevTab(_)
            | Action::Refresh
            | Action::Quit
            | Action::OpenHelp
            | Action::OpenOverview
            | Action::OpenThemes
            | Action::SetTheme(_)
            | Action::StartCommandLine
            | Action::YankPullRequest => return false,
            _ => {
                self.runtime.status =
                    "not available on the conversation tab".into();
            }
        }
        true
    }

    fn entry_here<'a>(&self, layout: &'a Layout) -> Option<&'a Entry> {
        layout
            .conversation
            .as_ref()?
            .entry_at(self.navigation.conversation.index)
    }

    fn thread_here(&self, layout: &Layout) -> Option<Arc<str>> {
        match self.entry_here(layout)? {
            Entry::Thread(id) => Some(id.clone()),
            _ => None,
        }
    }

    // What `y` and `gx` reach from the row under the cursor. Inside a thread
    // that is the comment the row belongs to, as in the diff.
    fn entry_link(&self, layout: &Layout) -> Option<Link> {
        let rows = layout.conversation.as_ref()?;
        let row = self.navigation.conversation.index;

        match rows.entry_at(row)? {
            Entry::Description(_) => Some(Link::PullRequest),
            Entry::Comment(id) => self
                .review
                .discussion
                .iter()
                .find(|comment| comment.id == *id)?
                .reply_target
                .clone()
                .map(Link::Discussion),
            Entry::Review(id) => self
                .review
                .reviews
                .iter()
                .find(|review| review.id == *id)?
                .link_target
                .clone()
                .map(Link::Review),
            Entry::Thread(id) => {
                let index = rows.get(row)?.comment?;
                self.thread(id)?
                    .comments
                    .get(index)?
                    .reply_target
                    .clone()
                    .map(Link::Comment)
            }
        }
    }

    fn show_in_diff(&mut self, layout: &Layout) {
        let Some(id) = self.thread_here(layout) else {
            self.runtime.status = "no thread here".into();
            return;
        };
        let Some(path) = self.thread(&id).map(|thread| thread.path.clone())
        else {
            return;
        };
        let Some(index) =
            self.shown_files().iter().position(|file| file.path == path)
        else {
            self.runtime.status =
                "this thread's file is not in the commits shown".into();
            return;
        };

        let Some((row, card)) = self
            .comment_stops(index, Threads::All)
            .into_iter()
            .find(|(_, card)| card.is_thread(&id))
        else {
            self.runtime.status = "this thread is not in the diff".into();
            return;
        };

        // The diff is laid out at the files tab's width, not this one's.
        self.navigation.tab = Tab::Files;
        self.set_selected_file(index, false);
        let layout = Layout::compute(layout.area(), self.view());
        self.land_on(row, Some(card), &layout);
    }

    fn step_entry(&mut self, direction: isize, count: usize, layout: &Layout) {
        let Some(rows) = layout.conversation.as_ref() else {
            return;
        };

        let cursor = &mut self.navigation.conversation;
        let index = rows.step_entry(cursor.index, direction, count);
        cursor.jump(index, rows.len(), layout.diff_viewport());
    }

    fn toggle_details_here(&mut self, layout: &Layout) -> bool {
        let Some(rows) = layout.conversation.as_ref() else {
            return false;
        };
        let Some((id, details)) = rows
            .get(self.navigation.conversation.index)
            .and_then(|row| row.details.clone())
        else {
            return false;
        };

        self.navigation.folds.toggle_details(id, details);
        self.forget_card_line();
        self.follow_conversation(layout);
        true
    }

    fn fold_entry(&mut self, open: Option<bool>, layout: &Layout) {
        let Some(rows) = layout.conversation.as_ref() else {
            return;
        };
        let row = self.navigation.conversation.index;
        let Some(entry) = rows.entry_at(row).cloned() else {
            return;
        };

        let is_open = open.unwrap_or_else(|| !self.is_entry_open(&entry));
        self.set_entry_open(&entry, is_open);
        if !is_open {
            self.navigation.conversation.index =
                rows.step_entry(row + 1, -1, 1);
        }

        self.follow_conversation(layout);
    }

    fn fold_all_entries(&mut self, is_open: bool, layout: &Layout) {
        let Some(rows) = layout.conversation.as_ref() else {
            return;
        };

        for entry in rows.entries() {
            self.set_entry_open(entry, is_open);
        }
        // Threads under a folded review are not on the page, yet they still
        // follow the rest.
        let threads: Vec<Arc<str>> = self
            .review
            .threads_by_path
            .values()
            .flatten()
            .map(|thread| thread.id.clone())
            .collect();
        for id in threads {
            self.navigation.folds.set(Card::Thread(id), is_open);
        }
        if !is_open {
            let row = self.navigation.conversation.index;
            self.navigation.conversation.index =
                rows.step_entry(row + 1, -1, 1);
        }

        self.follow_conversation(layout);
    }

    fn follow_conversation(&mut self, layout: &Layout) {
        let rows = layout.rebuild_conversation(self.view());
        self.navigation.conversation.jump(
            self.navigation.conversation.index,
            rows.len(),
            layout.diff_viewport(),
        );
    }

    fn is_entry_open(&self, entry: &Entry) -> bool {
        match entry {
            Entry::Thread(id) => self.is_card_open(&Card::Thread(id.clone())),
            _ => !self.navigation.conversation_closed.contains(entry.id()),
        }
    }

    // The diff keeps its place inside the card it has focused by line. A
    // thread folded or reshaped from here can leave that line behind, so the
    // focus goes back to the card's summary.
    const fn forget_card_line(&mut self) {
        if self.navigation.focused_card.is_some() {
            self.navigation.card_line = 0;
        }
    }

    fn set_entry_open(&mut self, entry: &Entry, is_open: bool) {
        match entry {
            Entry::Thread(id) => {
                self.navigation.folds.set(Card::Thread(id.clone()), is_open);
                self.forget_card_line();
            }
            _ if is_open => {
                self.navigation.conversation_closed.remove(entry.id());
            }
            _ => {
                self.navigation
                    .conversation_closed
                    .insert(entry.id().clone());
            }
        }
    }
}
