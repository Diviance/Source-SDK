//! Exact decimal chapter and volume number extraction helpers.

use mv_ext_sdk::normalize_decimal_str;
use regex::Regex;
use std::sync::LazyLock;

static CHAPTER_NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[/\s_-])(?:chapter|ch\.?|ep\.?|episode)[-._\s]*([0-9]+(?:\.[0-9]+)?)")
        .expect("valid chapter regex")
});

static VOLUME_NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s_-])(?:vol(?:ume)?\.?)[-._\s]*([0-9]+(?:\.[0-9]+)?)")
        .expect("valid volume regex")
});

/// Extracts a normalized decimal chapter number string (e.g. `"12.5"`) from a chapter title or URL.
#[must_use]
pub fn extract_chapter_number(name: &str, url: Option<&str>) -> Option<String> {
    for candidate in [Some(name), url].into_iter().flatten() {
        if let Some(caps) = CHAPTER_NUMBER_RE.captures(candidate)
            && let Some(m) = caps.get(1)
            && let Some(norm) = normalize_decimal_str(m.as_str())
        {
            return Some(norm);
        }
    }
    None
}

/// Extracts a normalized decimal volume number string from a chapter title.
#[must_use]
pub fn extract_volume_number(name: &str) -> Option<String> {
    let caps = VOLUME_NUMBER_RE.captures(name)?;
    let m = caps.get(1)?;
    normalize_decimal_str(m.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_decimal_chapter_and_volume_numbers() {
        assert_eq!(
            extract_chapter_number("Chapter 012.50: Side Story", None).as_deref(),
            Some("12.5")
        );
        assert_eq!(
            extract_chapter_number("Special Omake", Some("/series/x/ch-003/")).as_deref(),
            Some("3")
        );
        assert_eq!(
            extract_volume_number("Vol. 02 Chapter 10").as_deref(),
            Some("2")
        );
        assert_eq!(
            extract_chapter_number("Prologue", Some("/series/x/prologue/")),
            None
        );
    }
}
