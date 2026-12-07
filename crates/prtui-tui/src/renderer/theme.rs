use super::{Scheme, Schemes};
use ratatui::style::Color;

/// The terminal background class used by both syntax and diff rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

/// One palette for the whole renderer, with code colored from `syntax`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub mode: ThemeMode,
    /// The schemes this was picked from.
    pub schemes: Schemes,
    /// The detected terminal background this was blended against.
    pub terminal_background: Option<u32>,
    pub syntax: Scheme,
    pub background: Color,
    pub add: Color,
    pub delete: Color,
    pub add_emphasis: Color,
    pub delete_emphasis: Color,
    pub cursor: Color,
    pub selection: Color,
    pub hunk: Color,
    pub card: Color,
    pub search: Color,
    pub search_current: Color,
    pub ink: Color,
    pub dim: Color,
    pub muted: Color,
    pub code: Color,
    pub accent: Color,
    pub purple: Color,
    pub cyan: Color,
    pub success: Color,
    pub danger: Color,
    pub warning: Color,
    pub heading: Color,
}

const SELECTION: usize = 0x2;
const COMMENT: usize = 0x3;
const STATUS: usize = 0x4;
const RED: usize = 0x8;
const YELLOW: usize = 0xA;
const GREEN: usize = 0xB;
const CYAN: usize = 0xC;
const BLUE: usize = 0xD;
const MAGENTA: usize = 0xE;

const LUMA_MAX: u32 = 255_000;

impl Theme {
    /// Picks the scheme for the terminal background and blends against it.
    /// Without a detected background the dark scheme stands on its own.
    /// ANSI colors code from the terminal palette over the GitHub pair.
    pub fn new(schemes: Schemes, background: Option<u32>) -> Self {
        let theme = if *schemes.dark == Scheme::ANSI {
            let github = Self::new(Schemes::github(), background);
            let mut syntax = Scheme::ANSI;
            // Bright black is the background in some palettes, like Solarized.
            syntax.base[COMMENT] = github.syntax.base[COMMENT];
            Self {
                syntax,
                code: Color::Reset,
                ..github
            }
        } else if let Some(background) = background {
            let scheme = if is_light(background) {
                schemes.light
            } else {
                schemes.dark
            };
            Self::from_scheme(scheme, background)
        } else {
            Self::from_scheme(schemes.dark, schemes.dark.background())
        };

        Self {
            schemes,
            terminal_background: background,
            ..theme
        }
    }

    /// The same schemes, blended against a new terminal background.
    #[must_use]
    pub fn with_background(self, background: u32) -> Self {
        Self::new(self.schemes, Some(background))
    }

    pub fn dark() -> Self {
        let scheme = Schemes::github().dark;
        Self::from_scheme(scheme, scheme.background())
    }

    pub fn light() -> Self {
        let scheme = Schemes::github().light;
        Self::from_scheme(scheme, scheme.background())
    }

    pub fn from_scheme(scheme: &'static Scheme, background: u32) -> Self {
        let luma = luma(background);
        let foreground = rgb(scheme.foreground());
        let background = rgb(background);
        let base = |index: usize| rgb(scheme.base[index]);

        let mode = if luma >= LUMA_MAX / 2 {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };

        let strength = |dark: u16, light: u16| {
            let mixed =
                u32::from(dark) * (LUMA_MAX - luma) + u32::from(light) * luma;
            (mixed / LUMA_MAX) as u16
        };
        // A scheme whose text only just clears 4.5:1 still gets some tint.
        let legible = (contrast(foreground, background) * 0.8).min(4.5);
        let surface = |hue, dark, light| {
            fit(
                background,
                hue,
                strength(dark, light),
                &[foreground],
                legible,
            )
        };
        // Word-level highlights only carry short spans, so 3:1 is enough.
        let emphasis = |hue, dark, light| {
            fit(background, hue, strength(dark, light), &[foreground], 3.0)
        };

        let add = surface(base(GREEN), 26, 22);
        let delete = surface(base(RED), 18, 12);
        // Code stays readable on changed rows too, comments included.
        let text = |index, minimum| {
            let rows = [background, add, delete];
            fit(foreground, base(index), 100, &rows, minimum)
        };

        let mut syntax = *scheme;
        for index in std::iter::once(COMMENT).chain(RED..=0xF) {
            syntax.base[index] = hex(text(index, 3.0));
        }

        Self {
            mode,
            schemes: Schemes {
                light: scheme,
                dark: scheme,
            },
            terminal_background: None,
            syntax,
            background: Color::Reset,
            add,
            delete,
            add_emphasis: emphasis(base(GREEN), 45, 40),
            delete_emphasis: emphasis(base(RED), 35, 25),
            cursor: fit(
                background,
                base(SELECTION),
                100,
                &[foreground],
                legible,
            ),
            selection: surface(base(BLUE), 28, 32),
            hunk: surface(base(BLUE), 10, 12),
            card: surface(foreground, 18, 14),
            search: surface(base(YELLOW), 25, 30),
            search_current: emphasis(base(YELLOW), 55, 60),
            ink: background,
            dim: text(COMMENT, 3.0),
            muted: text(STATUS, 4.5),
            code: foreground,
            accent: base(BLUE),
            purple: base(MAGENTA),
            cyan: base(CYAN),
            success: base(GREEN),
            danger: base(RED),
            warning: base(YELLOW),
            heading: foreground,
        }
    }

    /// Mix a diff background toward the mode-appropriate selection color.
    pub fn cursor_background(self, background: Color) -> Color {
        mix(background, self.cursor, 45)
    }

    pub fn selection_background(self, background: Color) -> Color {
        mix(background, self.selection, 58)
    }
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn hex(color: Color) -> u32 {
    let Color::Rgb(r, g, b) = color else {
        return 0;
    };

    u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

pub(super) const fn is_light(hex: u32) -> bool {
    luma(hex) >= LUMA_MAX / 2
}

const fn luma(hex: u32) -> u32 {
    (hex >> 16 & 0xff) * 299 + (hex >> 8 & 0xff) * 587 + (hex & 0xff) * 114
}

// Backs the blend off until the result stays legible on every surface.
fn fit(
    from: Color,
    to: Color,
    mut percent: u16,
    surfaces: &[Color],
    minimum: f64,
) -> Color {
    let is_legible = |color| {
        surfaces
            .iter()
            .all(|&surface| contrast(color, surface) >= minimum)
    };

    while percent > 0 && !is_legible(mix(from, to, percent)) {
        percent -= 1;
    }

    mix(from, to, percent)
}

fn contrast(a: Color, b: Color) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[allow(clippy::suboptimal_flops)]
fn luminance(color: Color) -> f64 {
    let Color::Rgb(r, g, b) = color else {
        return 0.0;
    };

    let linear = |channel: u8| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };

    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn mix(from: Color, to: Color, percent: u16) -> Color {
    let Color::Rgb(fr, fg, fb) = from else {
        return to;
    };
    let Color::Rgb(tr, tg, tb) = to else {
        return to;
    };

    let channel = |a: u8, b: u8| {
        let mixed = u16::from(a) * (100 - percent) + u16::from(b) * percent;
        (mixed / 100) as u8
    };

    Color::Rgb(channel(fr, tr), channel(fg, tg), channel(fb, tb))
}

#[cfg(test)]
mod tests {
    use super::*;

    // About the smallest step in OKLab that reads as a different color.
    const NOTICEABLE: f64 = 0.02;

    #[test]
    fn every_bundled_scheme_draws_visible_rows() {
        for (slug, scheme) in Scheme::bundled() {
            let background = rgb(scheme.background());
            let theme = Theme::from_scheme(scheme, scheme.background());

            for (label, row, against) in [
                ("add", theme.add, background),
                ("delete", theme.delete, background),
                ("add and delete", theme.add, theme.delete),
                ("cursor", theme.cursor, background),
                ("selection", theme.selection, background),
                ("search", theme.search, background),
            ] {
                let distance = distance(row, against);
                assert!(
                    distance >= NOTICEABLE,
                    "{slug}: {label} differ by only {distance:.3}"
                );
            }
        }
    }

    #[allow(clippy::suboptimal_flops)]
    fn oklab(color: Color) -> [f64; 3] {
        let Color::Rgb(r, g, b) = color else {
            panic!("derived colors are RGB: {color:?}");
        };
        let linear = |channel: u8| {
            let value = f64::from(channel) / 255.0;
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        let (red, green, blue) = (linear(r), linear(g), linear(b));

        let long = (0.412_221_470_8 * red
            + 0.536_332_536_3 * green
            + 0.051_445_992_9 * blue)
            .cbrt();
        let medium = (0.211_903_498_2 * red
            + 0.680_699_545_1 * green
            + 0.107_396_956_6 * blue)
            .cbrt();
        let short = (0.088_302_461_9 * red
            + 0.281_718_837_6 * green
            + 0.629_978_700_5 * blue)
            .cbrt();

        [
            0.210_454_255_3 * long + 0.793_617_785 * medium
                - 0.004_072_046_8 * short,
            1.977_998_495_1 * long - 2.428_592_205 * medium
                + 0.450_593_709_9 * short,
            0.025_904_037_1 * long + 0.782_771_766_2 * medium
                - 0.808_675_766 * short,
        ]
    }

    fn distance(a: Color, b: Color) -> f64 {
        oklab(a)
            .iter()
            .zip(oklab(b))
            .map(|(x, y)| (x - y).powi(2))
            .sum::<f64>()
            .sqrt()
    }
}
