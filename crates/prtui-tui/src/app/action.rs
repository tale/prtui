use super::Tab;
use crate::expand::Reveal;
use crate::renderer::Schemes;

pub use super::editor::Edit;
pub use crate::vim::Motion;

/// The application's verb vocabulary.
///
/// App-level keys resolve to one of these, which keeps command parsing separate
/// from state transitions and testable without a terminal. Widget-internal
/// editing stays inside the input router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Refresh,
    Move(Motion),
    /// Counts say how many stops to take. Every command that repeats carries
    /// one, so a count prefix means the same thing wherever it is typed.
    NextFile(usize),
    PrevFile(usize),
    /// Jump to the next/previous thread, crossing into the following file
    /// with comments once the current one runs out.
    NextComment(usize, Threads),
    PrevComment(usize, Threads),
    TogglePane,
    ToggleTree,
    Activate,
    ToggleFold,
    OpenFold,
    CloseFold,
    OpenAllFolds,
    CloseAllFolds,
    LeaveThread,
    OpenTab(Tab),
    /// The tab to the right, or with a count the tab at that position, the
    /// way Vim's `{count}gt` picks a tab page.
    NextTab(Option<usize>),
    PrevTab(usize),
    FocusFiles,
    FocusDiff,
    /// `/` — filters the tree from the files pane, searches the open file from
    /// the diff pane. Which one is a property of app state, not of the key.
    StartFind,
    /// Drops whichever find state is live, leaving the view where it is.
    ClearFind,
    /// Back out of the innermost thing the reader is inside. Which one that is
    /// is a fact about app state, so the app decides rather than the keymap.
    Escape,
    AcceptFileFilter,
    CancelFileFilter,
    AcceptSearch,
    CancelSearch,
    NextMatch(usize),
    PrevMatch(usize),

    EnterVisual,
    LeaveVisual,

    /// Open the composer for the cursor line, the visual selection, or the
    /// focused thread, whichever the cursor is on.
    StartComment,
    /// Open the composer for the whole file, for a remark that belongs to no
    /// particular line. Reopens the file's existing draft if it has one.
    StartFileComment,
    CommitComment,
    CancelComment,
    /// Reopen the draft covering the cursor line.
    EditDraft,
    /// Throw away the draft covering the cursor line.
    DeleteDraft,
    /// Resolve the focused thread, or reopen it if it is already resolved.
    ToggleResolved,
    /// Open the diff at the thread under the cursor.
    ShowInDiff,
    /// Mark the open file as read through, or clear the mark.
    ToggleViewed,
    /// Pull part of the run of hidden lines the cursor rests on into the diff.
    Expand(Reveal),
    /// Pull in every run the open file's patch left out, at once.
    ExpandFile,

    /// Open the overlay that ships every draft as one review.
    StartSubmit,
    CommitSubmit,
    CancelSubmit,
    /// Step the verdict the review will carry.
    CycleEvent(isize),

    /// Open the `:` line, run what was typed into it, or drop it.
    StartCommandLine,
    RunCommandLine,
    CancelCommandLine,
    /// Walk the command history back (-1) or forward (1).
    WalkHistory(isize),
    /// A readline edit inside whichever prompt is open.
    EditLine(Edit),

    /// Open the key reference, open the description and the discussion, or
    /// close whichever of the two is being read.
    OpenHelp,
    OpenOverview,
    CloseOverlay,
    /// Open the panel that picks which commits the diff shows.
    OpenCommits,
    /// Open the theme list, which recolors the app as the cursor moves, or
    /// keep the theme under the cursor.
    OpenThemes,
    PickTheme,
    /// Switch straight to a theme named on the `:` line.
    SetTheme(Schemes),

    /// Hand the pull request to the browser, or put a link on the clipboard:
    /// to what the cursor is on, or to the pull request itself.
    OpenInBrowser,
    YankLink,
    YankPullRequest,

    Quit,
}

/// Which threads a comment jump stops at. Drafts are stops either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Threads {
    /// Skip resolved and outdated threads, which are not what a review is
    /// being read for.
    Open,
    All,
}

impl Action {
    /// Whether the action writes against the pull request's own diff, which a
    /// diff of some of its commits cannot be addressed in.
    pub const fn is_review_write(&self) -> bool {
        matches!(
            self,
            Self::NextComment(..)
                | Self::PrevComment(..)
                | Self::StartComment
                | Self::StartFileComment
                | Self::EditDraft
                | Self::DeleteDraft
                | Self::ToggleResolved
                | Self::ToggleViewed
        )
    }

    pub const fn is_local(&self) -> bool {
        !matches!(
            self,
            Self::NextComment(..)
                | Self::PrevComment(..)
                | Self::StartComment
                | Self::StartFileComment
                | Self::CommitComment
                | Self::CancelComment
                | Self::EditDraft
                | Self::DeleteDraft
                | Self::ToggleResolved
                | Self::ShowInDiff
                | Self::ToggleViewed
                | Self::StartSubmit
                | Self::CommitSubmit
                | Self::CancelSubmit
                | Self::CycleEvent(_)
                | Self::OpenOverview
                | Self::OpenTab(_)
                | Self::NextTab(_)
                | Self::PrevTab(_)
                | Self::OpenCommits
                | Self::OpenInBrowser
                | Self::YankLink
                | Self::YankPullRequest
        )
    }
}
