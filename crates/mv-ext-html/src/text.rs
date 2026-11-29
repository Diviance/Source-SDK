//! Text cleaning, HTML unescaping, `srcset` parsing, and deduplication utilities.

use scraper::Html;
use std::collections::HashSet;

/// Collapses all Unicode whitespace runs into single spaces and trims ends.
#[must_use]
pub fn normalize_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Decodes HTML entities iteratively (up to 4 passes) to handle double-escaped strings.
#[must_use]
pub fn unescape_html_recursive(raw: &str) -> String {
    let mut current = raw.to_owned();
    for _ in 0..4 {
        let decoded = html_escape::decode_html_entities(&current).into_owned();
        if decoded == current {
            break;
        }
        current = decoded;
    }
    current
}

/// Strips HTML tags into clean plain text, preserving paragraph/line breaks for `<br>`, `<p>`, `<div>`.
#[must_use]
pub fn strip_html_to_text(fragment: &str) -> String {
    if !fragment.contains('<') && !fragment.contains('&') {
        return normalize_whitespace(fragment);
    }
    let parsed = Html::parse_fragment(fragment);
    let mut out = String::new();
    collect_text(parsed.root_element(), &mut out);

    // Clean line-by-line whitespace while preserving explicit line breaks.
    let lines: Vec<String> = out
        .lines()
        .map(normalize_whitespace)
        .filter(|l| !l.is_empty())
        .collect();
    unescape_html_recursive(&lines.join("\n"))
}

fn collect_text(el: scraper::ElementRef<'_>, out: &mut String) {
    use scraper::node::Node;
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                out.push_str(&t.text);
            }
            Node::Element(e) => {
                let name = e.name();
                if matches!(name, "script" | "style" | "noscript") {
                    continue;
                }
                let is_block = matches!(
                    name,
                    "p" | "div" | "br" | "li" | "h1" | "h2" | "h3" | "h4" | "tr"
                );
                if is_block && !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
                if let Some(child_el) = scraper::ElementRef::wrap(child) {
                    collect_text(child_el, out);
                }
                if is_block && !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
            }
            _ => {}
        }
    }
}

/// Picks the best (highest-descriptor or last valid) candidate URL from an HTML `srcset` attribute.
#[must_use]
pub fn best_srcset_url(srcset: &str) -> Option<String> {
    let mut best: Option<(f64, String)> = None;
    let mut fallback: Option<String> = None;

    let mut skip_next_data_payload = false;
    for candidate in srcset.split(',') {
        if skip_next_data_payload {
            skip_next_data_payload = false;
            continue;
        }
        let mut parts = candidate.split_whitespace();
        let Some(url) = parts.next() else {
            continue;
        };
        if url.is_empty() || url.starts_with("data:") {
            if url.starts_with("data:") && parts.next().is_none() {
                skip_next_data_payload = true;
            }
            continue;
        }
        fallback = Some(url.to_owned());
        let score = parts
            .next()
            .and_then(|desc| {
                let d = desc.trim();
                d.strip_suffix('w')
                    .or_else(|| d.strip_suffix('x'))
                    .and_then(|n| n.parse::<f64>().ok())
            })
            .unwrap_or(0.0);

        if best.as_ref().is_none_or(|(s, _)| score >= *s) {
            best = Some((score, url.to_owned()));
        }
    }

    best.map(|(_, u)| u).or(fallback)
}

/// Deduplicates strings case-insensitively while preserving order and dropping blanks.
#[must_use]
pub fn dedup_case_insensitive(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_lowercase()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescapes_recursively_and_strips_html() {
        assert_eq!(
            unescape_html_recursive("A &amp;quot;B&amp;quot; &amp;amp; C"),
            "A \"B\" & C"
        );
        let text = strip_html_to_text("<p>First &amp; line</p><p>Second<br>Line</p>");
        assert_eq!(text, "First & line\nSecond\nLine");
    }

    #[test]
    fn picks_highest_srcset_candidate() {
        assert_eq!(
            best_srcset_url("https://cdn/1.jpg 1x, https://cdn/2.jpg 2x"),
            Some("https://cdn/2.jpg".to_owned())
        );
        assert_eq!(
            best_srcset_url("https://cdn/a.jpg 320w, https://cdn/b.jpg 1080w"),
            Some("https://cdn/b.jpg".to_owned())
        );
        assert_eq!(best_srcset_url("data:image/gif;base64,AAA"), None);
    }

    #[test]
    fn dedups_case_insensitively() {
        assert_eq!(
            dedup_case_insensitive([
                "Action".into(),
                "  ".into(),
                "action".into(),
                "Comedy".into()
            ]),
            vec!["Action", "Comedy"]
        );
    }
}
