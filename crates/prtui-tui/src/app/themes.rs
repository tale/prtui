//! Switching the color theme for the rest of the session.

use super::mode::Mode;
use super::{App, Pane};
use crate::layout::{Layout, panel_inner, theme_panel_area};
use crate::renderer::{Theme, choices};
use crate::vim::Cursor;

/// Whether the session is only a theme list, and whether it ended on a pick.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Picker {
    #[default]
    Off,
    Open,
    Picked,
}

impl App {
    /// Makes the theme list the whole session: keeping a theme or closing the
    /// list leaves.
    pub const fn set_picker(&mut self) {
        self.runtime.picker = Picker::Open;
        self.navigation.is_files_visible = false;
        self.navigation.pane = Pane::Diff;
    }

    pub fn is_picker(&self) -> bool {
        self.runtime.picker != Picker::Off
    }

    /// Whether the session ended by keeping a theme.
    pub fn is_picked(&self) -> bool {
        self.runtime.picker == Picker::Picked
    }

    pub(super) fn open_themes(&mut self, layout: &Layout) {
        let index = choices()
            .iter()
            .position(|choice| choice.schemes == self.theme.schemes)
            .unwrap_or(0);
        let viewport = panel_inner(theme_panel_area(layout.body)).height;

        self.navigation.mode = Mode::Themes;
        self.navigation.overlay_match = None;
        self.navigation.theme_origin = Some(self.theme.schemes);
        self.navigation.overlay = Cursor::default();
        self.navigation
            .overlay
            .jump(index, choices().len(), viewport.into());
    }

    /// Recolors the app with the theme under the cursor.
    pub(super) fn preview_theme(&mut self) {
        if self.overlay_mode() != Some(Mode::Themes) {
            return;
        }

        if let Some(choice) = choices().get(self.navigation.overlay.index) {
            let background = self.theme.terminal_background;
            self.set_theme(Theme::new(choice.schemes, background));
        }
    }

    pub(super) fn pick_theme(&mut self) {
        self.navigation.theme_origin = None;
        self.close_themes();

        if self.is_picker() {
            self.runtime.picker = Picker::Picked;
        }
    }

    pub(super) fn cancel_themes(&mut self) {
        if let Some(origin) = self.navigation.theme_origin.take() {
            let background = self.theme.terminal_background;
            self.set_theme(Theme::new(origin, background));
        }

        self.close_themes();
    }

    fn close_themes(&mut self) {
        self.navigation.mode = Mode::Normal;
        self.navigation.overlay = Cursor::default();
        self.navigation.overlay_match = None;

        if self.is_picker() {
            self.runtime.should_quit = true;
        }
    }
}
