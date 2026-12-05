use anyhow::Result;
use prtui_core::{ChangedFile, LineKind, parse_patch};
use prtui_tui::app::App;
use prtui_tui::app::keymap::Keymap;
use prtui_tui::renderer::{Scheme, Schemes, Theme, ThemeMode};
use prtui_tui::terminal;
use ratatui::style::Color;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;

use crate::{AppMessage, Effect, Message, ReviewExit, viewer_loop};

const SAMPLE: &[&str] = &[
    " #!/usr/bin/env python3",
    " import sys",
    " ",
    "-def greet(name):",
    "-    print(\"Hi \" + name)",
    "+def greet(name: str) -> None:",
    "+    print(f\"Hello, {name}!\")",
    " ",
    " ",
    " if __name__ == \"__main__\":",
    "-    greet(sys.argv[1])",
    "+    # Greet everyone named on the command line",
    "+    for name in sys.argv[1:]:",
    "+        greet(name)",
];

pub async fn run(is_json: bool) -> Result<()> {
    if is_json {
        print_json();
        return Ok(());
    }

    preview().await
}

// Each scheme is a file in the tree, showing the same sample diff.
async fn preview() -> Result<()> {
    let background = terminal::detect_background();
    let terminal_mode = Theme::new(Schemes::github(), background).mode;

    let mut files: Vec<ChangedFile> = Scheme::bundled()
        .map(|(slug, scheme)| {
            let mode = mode_of(&scheme);
            let note = if mode == terminal_mode {
                String::new()
            } else {
                format!(" made for {} terminals", name(mode))
            };
            sample(format!("{}/{slug}", name(mode)), &note)
        })
        .collect();
    files.push(sample("ansi".into(), " your terminal's own colors"));
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let picked = RefCell::new(None);
    let schemes = |app: &App| {
        let slug = app.current_path().and_then(|path| path.rsplit('/').next());
        let Some((slug, schemes)) =
            slug.and_then(|slug| Some((slug, Schemes::parse(slug)?)))
        else {
            return Schemes::github();
        };

        if app.is_picked() {
            *picked.borrow_mut() = Some(slug.to_owned());
        }
        schemes
    };

    let mut app = App::local(
        Theme::new(Schemes::github(), background),
        "themes".into(),
        files.clone(),
        HashMap::new(),
        HashMap::new(),
    );
    app.set_keymap(Keymap::preview());
    app.set_theme(Theme::new(schemes(&app), background));
    let mut theme = app.theme();

    terminal::scope(async |terminal, events| {
        viewer_loop(
            terminal,
            events,
            &mut theme,
            schemes,
            app,
            ReviewExit::Process,
            |effect, tx, _| {
                if effect == Effect::FetchFiles {
                    let files = Ok(files.clone());
                    let _ = tx.send(Message::App(AppMessage::Files(files)));
                }
                Ok(())
            },
        )
        .await
    })
    .await?;

    if let Some(slug) = picked.into_inner() {
        println!("--theme {slug}");
    }
    Ok(())
}

fn sample(path: String, note: &str) -> ChangedFile {
    let lines =
        parse_patch(&format!("@@ -1,9 +1,11 @@{note}\n{}", SAMPLE.join("\n")));
    let count = |kind| lines.iter().filter(|line| line.kind == kind).count();

    ChangedFile {
        path: path.into(),
        previous_path: None,
        status: "modified".into(),
        additions: count(LineKind::Added) as u32,
        deletions: count(LineKind::Removed) as u32,
        lines,
    }
}

fn print_json() {
    let list = Scheme::bundled()
        .map(|(slug, scheme)| {
            let theme = Theme::from_scheme(&scheme, scheme.background());
            let syntax = |index: usize| hex(theme.syntax.base[index]);
            json!({
                "slug": slug,
                "mode": name(theme.mode),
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

fn mode_of(scheme: &Scheme) -> ThemeMode {
    Theme::from_scheme(scheme, scheme.background()).mode
}

const fn name(mode: ThemeMode) -> &'static str {
    match mode {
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
