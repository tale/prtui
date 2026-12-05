use super::theme::is_light;
use ratatui::style::Color;
use std::sync::OnceLock;

pub(super) const SCHEMES: &[(&str, &str)] =
    include!(concat!(env!("OUT_DIR"), "/schemes.rs"));

/// A Base16 color scheme represented as 16 RGB colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scheme {
    pub base: [u32; 16],
}

/// Anytime a slot is above 24 bits, it actually references a terminal color.
/// Meaning to use the terminal palette rather than an RGB value.
const INDEXED: u32 = 1 << 24;
const DEFAULT: u32 = 2 << 24;

impl Scheme {
    /// The ANSI scheme is the terminal's colors made available to us
    pub const ANSI: Self = Self {
        base: [
            DEFAULT,
            DEFAULT,
            DEFAULT,
            INDEXED | 8,
            DEFAULT,
            DEFAULT,
            DEFAULT,
            DEFAULT,
            INDEXED | 1,
            INDEXED | 3,
            INDEXED | 3,
            INDEXED | 2,
            INDEXED | 6,
            INDEXED | 4,
            INDEXED | 5,
            INDEXED | 1,
        ],
    };

    /// Finds a bundled scheme by slug, ignoring case.
    pub fn named(slug: &str) -> Option<&'static Self> {
        Self::bundled()
            .find(|(known, _)| known.eq_ignore_ascii_case(slug))
            .map(|(_, scheme)| scheme)
    }

    /// Every bundled scheme with its slug.
    pub fn bundled() -> impl Iterator<Item = (&'static str, &'static Self)> {
        static BUNDLED: OnceLock<Vec<(&str, Scheme)>> = OnceLock::new();

        BUNDLED
            .get_or_init(|| {
                SCHEMES
                    .iter()
                    .filter_map(|(slug, text)| {
                        Some((*slug, Self::parse(text)?))
                    })
                    .collect()
            })
            .iter()
            .map(|(slug, scheme)| (*slug, scheme))
    }

    /// Reads the palette out of a Base16 scheme file.
    pub fn parse(text: &str) -> Option<Self> {
        let mut base = [None; 16];

        for line in text.lines() {
            let Some((key, value)) = line.trim().split_once(':') else {
                continue;
            };
            let Some(slot) = key.strip_prefix("base0") else {
                continue;
            };
            let Ok(index) = usize::from_str_radix(slot, 16) else {
                continue;
            };

            base[index] = hex(value);
        }

        let mut slots = [0; 16];
        for (slot, parsed) in slots.iter_mut().zip(base) {
            *slot = parsed?;
        }

        Some(Self { base: slots })
    }

    pub const fn background(&self) -> u32 {
        self.base[0x0]
    }

    pub const fn foreground(&self) -> u32 {
        self.base[0x5]
    }
}

/// Turns a slot into a terminal color.
pub const fn slot_color(slot: u32) -> Color {
    match slot >> 24 {
        1 => Color::Indexed((slot & 0xff) as u8),
        2 => Color::Reset,
        _ => Color::Rgb((slot >> 16) as u8, (slot >> 8) as u8, slot as u8),
    }
}

/// The schemes to use on light and dark terminal backgrounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schemes {
    pub light: &'static Scheme,
    pub dark: &'static Scheme,
}

impl Schemes {
    pub fn github() -> Self {
        let named = |slug| Scheme::named(slug).expect("GitHub is bundled");
        Self {
            light: named("github"),
            dark: named("github-dark"),
        }
    }

    /// Reads `auto`, `ansi`, one scheme, or Ghostty's `light:NAME,dark:NAME`.
    pub fn parse(value: &str) -> Option<Self> {
        if value == "auto" {
            return Some(Self::github());
        }

        if value == "ansi" {
            return Some(Self {
                light: &Scheme::ANSI,
                dark: &Scheme::ANSI,
            });
        }

        if !value.contains(',') {
            let scheme = Scheme::named(value)?;
            return Some(Self {
                light: scheme,
                dark: scheme,
            });
        }

        let (mut light, mut dark) = (None, None);
        for part in value.split(',') {
            match part.trim().split_once(':') {
                Some(("light", name)) => light = Scheme::named(name.trim()),
                Some(("dark", name)) => dark = Scheme::named(name.trim()),
                _ => return None,
            }
        }

        Some(Self {
            light: light?,
            dark: dark?,
        })
    }
}

/// A theme `--theme` takes by name.
pub struct Choice {
    pub name: &'static str,
    pub schemes: Schemes,
    /// What the theme is made for, in a word or two.
    pub note: &'static str,
}

/// `auto`, `ansi`, then every bundled scheme.
pub fn choices() -> &'static [Choice] {
    static CHOICES: OnceLock<Vec<Choice>> = OnceLock::new();

    CHOICES.get_or_init(|| {
        let ansi = Schemes {
            light: &Scheme::ANSI,
            dark: &Scheme::ANSI,
        };
        let mut choices = vec![
            Choice {
                name: "auto",
                schemes: Schemes::github(),
                note: "follows terminal",
            },
            Choice {
                name: "ansi",
                schemes: ansi,
                note: "terminal palette",
            },
        ];

        choices.extend(Scheme::bundled().map(|(name, scheme)| Choice {
            name,
            schemes: Schemes {
                light: scheme,
                dark: scheme,
            },
            note: if is_light(scheme.background()) {
                "light"
            } else {
                "dark"
            },
        }));
        choices
    })
}

// Values look like `"#191724"`, sometimes with a trailing comment.
fn hex(value: &str) -> Option<u32> {
    let digits = value.trim().trim_start_matches('"').strip_prefix('#')?;
    u32::from_str_radix(digits.get(..6)?, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_bundled_scheme() {
        for (name, text) in SCHEMES {
            assert!(Scheme::parse(text).is_some(), "{name} does not parse");
        }

        let github = Scheme::named("GitHub-Dark").unwrap();
        assert_eq!(github.background(), 0x0d1117);
        assert_eq!(github.base[0x8], 0xff7b72);
        assert_eq!(Scheme::parse("base00: \"#0d1117\""), None);
    }

    #[test]
    fn parses_theme_pairs() {
        let mocha = Scheme::named("catppuccin-mocha").unwrap();
        let latte = Scheme::named("catppuccin-latte").unwrap();

        let pair =
            Schemes::parse("dark:Catppuccin-Mocha, light:catppuccin-latte");
        assert_eq!(
            pair,
            Some(Schemes {
                light: latte,
                dark: mocha
            })
        );

        let single = Schemes::parse("catppuccin-mocha");
        assert_eq!(
            single,
            Some(Schemes {
                light: mocha,
                dark: mocha
            })
        );

        assert_eq!(Schemes::parse("auto"), Some(Schemes::github()));
        assert_eq!(Schemes::parse("light:catppuccin-latte,dark:nope"), None);
    }
}
