use super::action::{Action, Motion};
use super::command::{self, Count};
use crate::renderer::Schemes;

/// The short spellings Vim trained everyone to type. Anything else is looked
/// up in the command table under its own name, so `:next-comment` works
/// without an entry here.
const ALIASES: &[(&str, &str)] = &[
    ("e", "refresh"),
    ("edit", "refresh"),
    ("q", "quit"),
    ("qa", "quit"),
    ("w", "submit"),
    ("write", "submit"),
    ("h", "help"),
    ("colo", "theme"),
    ("colorscheme", "theme"),
    ("themes", "theme"),
    ("tree", "toggle-tree"),
    ("o", "open"),
    ("y", "yank"),
    ("noh", "clear-find"),
    ("nohlsearch", "clear-find"),
    // Vim's quickfix list steps through problems, and its buffer list through
    // files. Here those are the open threads and the changed files.
    ("cn!", "next-any-comment"),
    ("cnext!", "next-any-comment"),
    ("cp!", "prev-any-comment"),
    ("cprevious!", "prev-any-comment"),
    ("cN!", "prev-any-comment"),
    ("cNext!", "prev-any-comment"),
    ("cn", "next-comment"),
    ("cnext", "next-comment"),
    ("cp", "prev-comment"),
    ("cprevious", "prev-comment"),
    ("cN", "prev-comment"),
    ("cNext", "prev-comment"),
    ("bn", "next-file"),
    ("bnext", "next-file"),
    ("bp", "prev-file"),
    ("bprevious", "prev-file"),
    ("bN", "prev-file"),
    ("bNext", "prev-file"),
    // Vim's tab pages are the closest thing to these tabs.
    ("tabn", "next-tab"),
    ("tabnext", "next-tab"),
    ("tabp", "prev-tab"),
    ("tabprevious", "prev-tab"),
    ("tabN", "prev-tab"),
    ("tabNext", "prev-tab"),
];

/// Resolves a `:` line into the action it names.
///
/// A bare number is a line to jump to. Anything else is a command, which is
/// the same vocabulary the keys are bound to. Only `theme` takes an argument,
/// the name of the theme to switch to.
pub fn parse(line: &str) -> Result<Option<Action>, String> {
    let text = line.trim();
    if text.is_empty() {
        return Ok(None);
    }

    if text == "$" {
        return Ok(Some(Action::Move(Motion::Bottom)));
    }

    if text.chars().all(|character| character.is_ascii_digit()) {
        let number = text
            .parse()
            .map_err(|_| format!("line out of range: {text}"))?;
        return Ok(Some(Action::Move(Motion::Line(number))));
    }

    let (word, argument) = text
        .split_once(char::is_whitespace)
        .map_or((text, ""), |(word, rest)| (word, rest.trim()));

    // Vim's `!` forces a command past unsaved changes. Nothing here is
    // unsaved, so `:e!` and `:q!` mean what they do without it, unless the
    // bang is an alias of its own.
    let bare = word.strip_suffix('!').unwrap_or(word);
    let alias = |text| {
        ALIASES
            .iter()
            .find(|(alias, _)| *alias == text)
            .map(|(_, name)| *name)
    };
    let name = alias(word).or_else(|| alias(bare)).unwrap_or(bare);

    let Some(command) = command::find(name) else {
        return Err(format!("not a command: {word}"));
    };

    if argument.is_empty() {
        return Ok(Some((command.build)(Count::default())));
    }

    if command.name != "theme" {
        return Err(format!("{word} takes no argument"));
    }

    Schemes::parse(argument)
        .map(|schemes| Some(Action::SetTheme(schemes)))
        .ok_or_else(|| format!("not a theme: {argument}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::action::Threads;

    fn run(line: &str) -> Result<Option<Action>, String> {
        parse(line)
    }

    #[test]
    fn a_bare_number_is_a_line() {
        assert_eq!(run("42"), Ok(Some(Action::Move(Motion::Line(42)))));
        assert_eq!(run("  7  "), Ok(Some(Action::Move(Motion::Line(7)))));
        assert_eq!(run("$"), Ok(Some(Action::Move(Motion::Bottom))));
        assert_eq!(run(""), Ok(None));
    }

    #[test]
    fn a_name_is_looked_up_in_the_command_table() {
        assert_eq!(run("e"), Ok(Some(Action::Refresh)));
        assert_eq!(run("edit"), Ok(Some(Action::Refresh)));
        assert_eq!(run("refresh"), Ok(Some(Action::Refresh)));
        assert_eq!(run("q"), Ok(Some(Action::Quit)));
        assert_eq!(run("w"), Ok(Some(Action::StartSubmit)));
        assert_eq!(run("submit"), Ok(Some(Action::StartSubmit)));
        assert_eq!(
            run("next-comment"),
            Ok(Some(Action::NextComment(1, Threads::Open)))
        );
        assert_eq!(run("tree"), Ok(Some(Action::ToggleTree)));
        assert_eq!(run("cn"), Ok(Some(Action::NextComment(1, Threads::Open))));
        assert_eq!(run("cn!"), Ok(Some(Action::NextComment(1, Threads::All))));
        assert_eq!(run("bp"), Ok(Some(Action::PrevFile(1))));
        assert_eq!(run("tabn"), Ok(Some(Action::NextTab(None))));
        assert_eq!(run("tabp"), Ok(Some(Action::PrevTab(1))));
    }

    #[test]
    fn a_bang_runs_the_command_it_follows() {
        assert_eq!(run("e!"), Ok(Some(Action::Refresh)));
        assert_eq!(run("q!"), Ok(Some(Action::Quit)));
        assert_eq!(run("refresh!"), Ok(Some(Action::Refresh)));
        assert_eq!(run("nope!"), Err("not a command: nope!".to_owned()));
    }

    #[test]
    fn a_theme_can_be_named_on_the_line() {
        let nord = Schemes::parse("nord").unwrap();

        assert_eq!(run("colo nord"), Ok(Some(Action::SetTheme(nord))));
        assert_eq!(run("theme  nord "), Ok(Some(Action::SetTheme(nord))));
        assert_eq!(run("colo nope"), Err("not a theme: nope".to_owned()));
        assert_eq!(run("e nord"), Err("e takes no argument".to_owned()));
    }

    #[test]
    fn an_unknown_command_says_so() {
        assert_eq!(run("nope"), Err("not a command: nope".to_owned()));
    }

    /// A count typed at the line has to survive the parse rather than
    /// overflowing into a wrong jump.
    #[test]
    fn an_unrepresentable_line_is_refused() {
        let huge = "9".repeat(40);
        assert_eq!(run(&huge), Err(format!("line out of range: {huge}")));
    }
}
