//! Shared reusable theme engines (`Madara`, `MadaraNoAjax`, `MangaK`, `MangaTaro`) and
//! common date, chapter, and filter utilities for MangaVault extensions.

pub mod chapter;
pub mod date;
pub mod filter;
pub mod madara;
pub mod mangak;
pub mod mangataro;

pub use chapter::{extract_chapter_number, extract_volume_number};
pub use date::{parse_date, parse_date_at};
pub use filter::{
    FilterValues, filter_checkbox, filter_group, filter_header, filter_select, filter_separator,
    filter_sort, filter_text, filter_tristate,
};
pub use madara::{AuthorMapping, ChapterMode, MadaraConfig, MadaraTheme, QualityMode};
pub use mangak::{MangaKConfig, MangaKTheme};
pub use mangataro::{MangaTaroConfig, MangaTaroTheme, chapter_token, md5_hex};
