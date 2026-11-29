use mv_ext_proto::v2;
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashMap;
use url::Url;

pub const REDACTED: &str = "[redacted]";
pub const MAX_PAGE_TITLE_CHARS: usize = 120;
pub const MAX_SUMMARY_CHARS: usize = 500;
pub const MAX_STDERR_TAIL_BYTES: usize = 8192;

const SENSITIVE_QUERY_TOKENS: &[&str] = &[
    "token", "key", "pass", "auth", "hash", "sig", "secret", "cookie", "session",
];

const SENSITIVE_CONTEXT_KEYS: &[&str] = &[
    "cookie",
    "set-cookie",
    "authorization",
    "proxy-authorization",
    "password",
    "secret",
    "token",
    "api_key",
    "apikey",
];

const HEADER_NAMES: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
];

/// Mandatory redactor scrubbing secrets, sensitive headers, and sensitive query parameters
/// before diagnostics, stderr tails, or URLs leave the extension host/worker boundary.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    secrets: Vec<SecretString>,
}

impl Redactor {
    #[must_use]
    pub fn new(secrets: impl IntoIterator<Item = SecretString>) -> Self {
        let filtered = secrets
            .into_iter()
            .filter(|s| !s.expose_secret().is_empty())
            .collect();
        Self { secrets: filtered }
    }

    pub fn add_secret(&mut self, secret: SecretString) {
        if !secret.expose_secret().is_empty() {
            self.secrets.push(secret);
        }
    }

    /// Scrubs sensitive query parameters and userinfo passwords from a URL.
    #[must_use]
    pub fn redact_url(&self, raw: &str) -> String {
        let Ok(mut parsed) = Url::parse(raw) else {
            return self.redact_text(raw);
        };

        if parsed.password().is_some() {
            let _ = parsed.set_password(Some(REDACTED));
        }

        if parsed.query().is_some() {
            let pairs: Vec<(String, String)> = parsed
                .query_pairs()
                .map(|(k, v)| {
                    if is_sensitive_param_name(&k) {
                        (k.into_owned(), REDACTED.to_owned())
                    } else {
                        (k.into_owned(), self.redact_secrets_only(&v))
                    }
                })
                .collect();

            if pairs.is_empty() {
                parsed.set_query(None);
            } else {
                let mut qp = parsed.query_pairs_mut();
                qp.clear();
                for (k, v) in pairs {
                    qp.append_pair(&k, &v);
                }
            }
        }

        self.redact_secrets_only(parsed.as_str())
    }

    /// Scrubs registered secrets, sensitive HTTP headers, and sensitive `key=value` pairs.
    #[must_use]
    pub fn redact_text(&self, input: &str) -> String {
        let lower = input.to_ascii_lowercase();
        if lower.contains("<!doctype html") || lower.contains("<html>") || lower.contains("<html ")
        {
            return "[HTML omitted]".to_owned();
        }
        let mut out = self.redact_secrets_only(input);
        out = scrub_headers(&out);
        out = scrub_query_pairs_in_text(&out);
        out
    }

    /// Scrubs all fields and `debug_context` entries on a `DiagnosticError` in place.
    pub fn redact_diagnostic_error(&self, err: &mut v2::DiagnosticError) {
        err.summary = truncate_chars(&self.redact_text(&err.summary), MAX_SUMMARY_CHARS);
        err.remediation_hint =
            truncate_chars(&self.redact_text(&err.remediation_hint), MAX_SUMMARY_CHARS);
        err.code = truncate_chars(&self.redact_text(&err.code), 150);

        let mut cleaned: HashMap<String, String> = HashMap::with_capacity(err.debug_context.len());
        for (k, v) in std::mem::take(&mut err.debug_context) {
            let lower_k = k.to_ascii_lowercase();
            if SENSITIVE_CONTEXT_KEYS.iter().any(|blocked| {
                lower_k == *blocked || lower_k.contains("password") || lower_k.contains("cookie")
            }) || ["headers", "body", "html", "payload", "raw_response"]
                .iter()
                .any(|part| lower_k.contains(part))
            {
                continue;
            }

            let scrubbed = match lower_k.as_str() {
                "url" | "url_path" | "final_url" | "target_url" => self.redact_url(&v),
                "page_title" => truncate_chars(&self.redact_text(&v), MAX_PAGE_TITLE_CHARS),
                "stderr_tail" => truncate_utf8_tail(&self.redact_text(&v), MAX_STDERR_TAIL_BYTES),
                _ => truncate_chars(&self.redact_text(&v), MAX_SUMMARY_CHARS),
            };
            cleaned.insert(truncate_chars(&self.redact_text(&k), 96), scrubbed);
        }
        err.debug_context = cleaned;
    }

    fn redact_secrets_only(&self, input: &str) -> String {
        let mut out = input.to_owned();
        for secret in &self.secrets {
            let raw = secret.expose_secret();
            if !raw.is_empty() && out.contains(raw) {
                out = out.replace(raw, REDACTED);
            }
        }
        out
    }
}

fn is_sensitive_param_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_QUERY_TOKENS.iter().any(|tok| lower.contains(tok))
}

fn scrub_headers(input: &str) -> String {
    let mut lines = Vec::new();
    for line in input.split_inclusive('\n') {
        lines.push(scrub_headers_in_line(line));
    }
    if lines.is_empty() {
        String::new()
    } else {
        lines.concat()
    }
}

fn scrub_headers_in_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let position = HEADER_NAMES
        .iter()
        .flat_map(|name| lower.match_indices(name))
        .filter_map(|(start, name)| {
            if start > 0 {
                let prev = lower.as_bytes()[start - 1];
                if prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'-') {
                    return None;
                }
            }
            let end = start + name.len();
            let suffix = lower[end..].trim_start_matches(['"', '\'', '\\', ' ', '\t']);
            suffix
                .starts_with(':')
                .then_some((start, lower.len() - suffix.len() + 1))
        })
        .min_by_key(|(start, _)| *start);
    let Some((_, value_start)) = position else {
        return line.to_owned();
    };
    let suffix = if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    format!("{} {REDACTED}{suffix}", &line[..value_start])
}

fn scrub_query_pairs_in_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'=' && i > 0 {
            // Find the start of the parameter key immediately preceding '='.
            let mut key_start = i;
            while key_start > 0 {
                let b = bytes[key_start - 1];
                if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'%') {
                    key_start -= 1;
                } else {
                    break;
                }
            }
            let key = &lower[key_start..i];
            let decoded = key
                .contains('%')
                .then(|| {
                    url::form_urlencoded::parse(key.as_bytes())
                        .next()
                        .map(|(name, _)| name)
                })
                .flatten();
            if !key.is_empty() && is_sensitive_param_name(decoded.as_deref().unwrap_or(key)) {
                let mut val_end = i + 1;
                while val_end < bytes.len() {
                    let b = bytes[val_end];
                    if b == b'&'
                        || b == b'"'
                        || b == b'\''
                        || b == b')'
                        || b == b'>'
                        || b.is_ascii_whitespace()
                    {
                        break;
                    }
                    val_end += 1;
                }
                out.push('=');
                out.push_str(REDACTED);
                i = val_end;
                continue;
            }
        }
        // Advance by one UTF-8 char.
        let ch = input[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Truncates `s` to at most `max_chars` Unicode scalar values, appending `…` if truncated.
#[must_use]
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut iter = s.char_indices();
    if let Some((idx, _)) = iter.nth(max_chars) {
        let mut prefix = s[..idx].to_owned();
        if let Some((last_idx, _)) = prefix.char_indices().next_back()
            && max_chars > 1
        {
            prefix.truncate(last_idx);
            prefix.push('…');
        }
        prefix
    } else {
        s.to_owned()
    }
}

/// Keeps the trailing `max_bytes` of `s`, aligned cleanly to a UTF-8 character boundary.
#[must_use]
pub fn truncate_utf8_tail(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut start = s.len().saturating_sub(max_bytes);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_owned()
}

impl Redactor {
    /// Scrubs a non-fatal parser warning in place.
    pub fn redact_warning(&self, warn: &mut v2::DiagnosticWarning) {
        warn.message = truncate_chars(&self.redact_text(&warn.message), MAX_SUMMARY_CHARS);
        warn.field = self.redact_text(&warn.field);
    }

    /// Scrubs every warning in a `ResponseMeta` in place.
    pub fn redact_response_meta(&self, meta: &mut v2::ResponseMeta) {
        for field in &mut meta.present_optional_fields {
            *field = self.redact_text(field);
        }
        for w in &mut meta.warnings {
            self.redact_warning(w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_urls_headers_secrets_and_context() {
        let r = Redactor::new([SecretString::from("hunter2_pw".to_owned())]);
        let url = r.redact_url("https://u:p4ss@x.invalid/a?token=abc&sig=zz&page=3");
        assert!(!url.contains("p4ss") && !url.contains("abc") && !url.contains("zz"));
        assert!(url.contains("page=3"));

        let text = r.redact_text("Authorization: Bearer jwt123\nCookie: sid=1\nboom hunter2_pw");
        assert!(
            !text.contains("jwt123") && !text.contains("sid=1") && !text.contains("hunter2_pw")
        );

        let mut d = v2::DiagnosticError {
            summary: "fail hunter2_pw ?auth=qq".to_owned(),
            debug_context: HashMap::from([
                ("cookie".to_owned(), "a=b".to_owned()),
                ("Password".to_owned(), "x".to_owned()),
                (
                    "url".to_owned(),
                    "https://x.invalid/?api_key=k1&p=2".to_owned(),
                ),
                ("page_title".to_owned(), "T".repeat(300)),
            ]),
            ..Default::default()
        };
        r.redact_diagnostic_error(&mut d);
        assert!(!d.summary.contains("hunter2_pw") && !d.summary.contains("qq"));
        assert!(!d.debug_context.contains_key("cookie"));
        assert!(!d.debug_context.contains_key("Password"));
        assert!(!d.debug_context["url"].contains("k1"));
        assert!(d.debug_context["page_title"].chars().count() <= MAX_PAGE_TITLE_CHARS);
    }

    #[test]
    fn scrubs_response_meta_warnings() {
        let r = Redactor::new([SecretString::from("sekrit".to_owned())]);
        let mut meta = v2::ResponseMeta {
            warnings: vec![v2::DiagnosticWarning {
                code: "optional_selector_miss".to_owned(),
                field: "manga.synopsis".to_owned(),
                message: "miss on https://x.invalid/?token=t1 with sekrit".to_owned(),
            }],
            ..Default::default()
        };
        r.redact_response_meta(&mut meta);
        let m = &meta.warnings[0].message;
        assert!(!m.contains("t1") && !m.contains("sekrit"), "{m}");
    }

    #[test]
    fn utf8_safe_truncation() {
        let s = "é".repeat(5000);
        let t = truncate_utf8_tail(&s, 8192);
        assert!(t.len() <= 8192);
        assert_eq!(truncate_chars("abc", 10), "abc");
    }
}
