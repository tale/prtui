use prtui_tui::renderer::{Scheme, Theme, ThemeMode};
use ratatui::style::Color;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::IsTerminal;

pub fn print(is_json: bool) {
    let themes: Vec<_> = Scheme::bundled()
        .map(|(slug, scheme)| {
            (
                slug,
                scheme,
                Theme::from_scheme(&scheme, scheme.background()),
            )
        })
        .collect();

    if !is_json {
        let width = themes.iter().map(|(slug, ..)| slug.len()).max();
        let width = width.unwrap_or_default();
        let is_terminal = std::io::stdout().is_terminal();

        for (slug, scheme, theme) in &themes {
            let mode = mode(theme);
            if is_terminal {
                println!("{slug:<width$}  {mode:<5}  {}", stripe(scheme));
            } else {
                println!("{slug:<width$}  {mode}");
            }
        }
        return;
    }

    let list = themes
        .iter()
        .map(|(slug, scheme, theme)| {
            let syntax = |index: usize| hex(theme.syntax.base[index]);
            json!({
                "slug": slug,
                "mode": mode(theme),
                "colors": {
                    "background": hex(scheme.background()),
                    "foreground": rgb(theme.code),
                    "dim": rgb(theme.dim),
                    "muted": rgb(theme.muted),
                    "comment": syntax(0x3),
                    "red": syntax(0x8),
                    "orange": syntax(0x9),
                    "yellow": syntax(0xA),
                    "green": syntax(0xB),
                    "cyan": syntax(0xC),
                    "blue": syntax(0xD),
                    "magenta": syntax(0xE),
                    "hunk": rgb(theme.hunk),
                    "add": rgb(theme.add),
                    "delete": rgb(theme.delete),
                    "addEmphasis": rgb(theme.add_emphasis),
                    "deleteEmphasis": rgb(theme.delete_emphasis),
                },
            })
        })
        .collect();

    println!("{}", Value::Array(list));
}

// The sixteen slots as truecolor blocks, base00 first.
fn stripe(scheme: &Scheme) -> String {
    let mut stripe = String::new();
    for color in scheme.base {
        let (r, g, b) = (color >> 16, color >> 8 & 0xff, color & 0xff);
        let _ = write!(stripe, "\x1b[48;2;{r};{g};{b}m  ");
    }

    stripe + "\x1b[0m"
}

const fn mode(theme: &Theme) -> &'static str {
    match theme.mode {
        ThemeMode::Dark => "dark",
        ThemeMode::Light => "light",
    }
}

fn hex(color: u32) -> String {
    format!("#{color:06x}")
}

fn rgb(color: Color) -> String {
    let Color::Rgb(r, g, b) = color else {
        unreachable!("derived colors are RGB");
    };

    format!("#{r:02x}{g:02x}{b:02x}")
}
