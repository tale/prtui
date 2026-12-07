mod highlight;
pub mod markdown;
mod scheme;
mod theme;

pub use highlight::{Segment, highlight_code, highlight_file, preload};
pub use scheme::{Choice, Scheme, Schemes, choices};
pub use theme::{Theme, ThemeMode};
