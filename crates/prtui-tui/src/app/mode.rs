use std::ops::RangeInclusive;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// Line-wise selection over diff rows. Character-wise selection has no
    /// meaning here: review comments anchor to whole lines.
    Visual,
    /// Composing a comment body; keys belong to the editor widget.
    Insert,
    /// Editing the file tree's path filter.
    Filter,
    /// Typing a query against the open file's code and comments.
    Search,
    /// Typing a `:` command.
    CommandLine,
    /// Reading the key reference, which scrolls and does nothing else.
    Help,
    /// Reading the pull request's description and its discussion, which scrolls
    /// the same way the reference does.
    Overview,
    /// Picking the commits the diff shows.
    Commits,
    /// Choosing a color theme, which the app previews as the cursor moves.
    Themes,
    /// Choosing a verdict and writing the summary that ships the review.
    Submit,
}

impl Mode {
    /// The letter the keymap table names this mode by, the way Vim's `nmap`
    /// and `imap` name theirs.
    pub const fn from_letter(letter: char) -> Option<Self> {
        Some(match letter {
            'n' => Self::Normal,
            'v' => Self::Visual,
            'i' => Self::Insert,
            'f' => Self::Filter,
            's' => Self::Search,
            'c' => Self::CommandLine,
            'h' => Self::Help,
            'o' => Self::Overview,
            'l' => Self::Commits,
            't' => Self::Themes,
            'r' => Self::Submit,
            _ => return None,
        })
    }

    /// Where a digit is a count prefix rather than something to type.
    pub const fn takes_count(self) -> bool {
        matches!(
            self,
            Self::Normal
                | Self::Visual
                | Self::Help
                | Self::Overview
                | Self::Commits
                | Self::Themes
        )
    }

    /// Whether the mode is reading a panel floating over the panes. All of
    /// them scroll one list and close, so the app moves them as one.
    pub const fn is_overlay(self) -> bool {
        matches!(
            self,
            Self::Help | Self::Overview | Self::Commits | Self::Themes
        )
    }

    /// Whether the mode is editing a line of text of its own.
    pub const fn is_prompt(self) -> bool {
        matches!(
            self,
            Self::Insert
                | Self::Filter
                | Self::Search
                | Self::CommandLine
                | Self::Submit
        )
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => " NORMAL ",
            Self::Visual => " VISUAL ",
            Self::Insert => " INSERT ",
            Self::Filter => " FILTER ",
            Self::Search => " SEARCH ",
            Self::CommandLine => " COMMAND ",
            Self::Help => " HELP ",
            Self::Overview => " OVERVIEW ",
            Self::Commits => " COMMITS ",
            Self::Themes => " THEMES ",
            Self::Submit => " SUBMIT ",
        }
    }
}

/// An inclusive span of diff rows, anchored where visual mode began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub const fn at(row: usize) -> Self {
        Self {
            anchor: row,
            head: row,
        }
    }

    pub fn range(&self) -> RangeInclusive<usize> {
        let low = self.anchor.min(self.head);
        let high = self.anchor.max(self.head);

        low..=high
    }

    pub fn contains(&self, row: usize) -> bool {
        self.range().contains(&row)
    }

    pub fn row_count(&self) -> usize {
        let range = self.range();

        range.end() - range.start() + 1
    }
}
