use super::action::Action;
use super::{App, Card, SummaryState, Tab};
use crate::layout::Layout;
use crate::layout::conversation::Entry;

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
