use anyhow::Result;
use prtui_core::{ChangedFile, LineKind, parse_patch};
use prtui_tui::app::App;
use prtui_tui::app::action::Action;
use prtui_tui::layout::Layout;
use prtui_tui::renderer::{Scheme, Schemes, Theme, ThemeMode, choices};
use prtui_tui::terminal;
use ratatui::style::Color;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

use crate::{AppMessage, Effect, Message, ReviewExit, viewer_loop};

const PATH: &str = "greet.py";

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

pub async fn run(is_json: bool, schemes: Schemes) -> Result<()> {
    if is_json {
        print_json();
        return Ok(());
    }

    let mut theme = Theme::new(schemes, terminal::detect_background());
    let file = sample();
    // The whole file, so the diff knows nothing follows the sample.
    let content = file
        .lines
        .iter()
        .filter(|line| matches!(line.kind, LineKind::Context | LineKind::Added))
        .map(|line| line.text.clone())
        .collect();
    let blobs = HashMap::from([(file.path.clone(), content)]);

    let mut app = App::local(
        theme,
        String::new(),
        vec![file.clone()],
        blobs,
        HashMap::new(),
    );
    app.set_picker();

    terminal::scope(async |terminal, events| {
        let layout = Layout::compute(terminal.get_frame().area(), app.view());
        app.apply(&Action::OpenThemes, &layout);

        viewer_loop(
            terminal,
            events,
            &mut theme,
            &mut app,
            ReviewExit::Process,
            |effect, tx, _| {
                if effect == Effect::FetchFiles {
                    let files = Ok(vec![file.clone()]);
                    let _ = tx.send(Message::App(AppMessage::Files(files)));
                }
                Ok(())
            },
        )
        .await
    })
    .await?;

    let picked = choices()
        .iter()
        .find(|choice| choice.schemes == app.theme().schemes);
    if let Some(choice) = picked.filter(|_| app.is_picked()) {
        println!("--theme {}", choice.name);
    }
    Ok(())
}

fn sample() -> ChangedFile {
    let lines =
        parse_patch(&format!("@@ -1,9 +1,11 @@\n{}", SAMPLE.join("\n")));
    let count = |kind| lines.iter().filter(|line| line.kind == kind).count();

    ChangedFile {
        path: Arc::from(PATH),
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
            let theme = Theme::from_scheme(scheme, scheme.background());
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
