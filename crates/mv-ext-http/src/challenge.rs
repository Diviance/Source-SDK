//! Anti-bot challenge detection matching MangaVault's proven Cloudflare/DDoS-Guard heuristics.

use reqwest::header::HeaderMap;

pub const CHALLENGE_INSPECT_LIMIT: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeKind {
    Cloudflare,
    DdosGuard,
    Generic,
}

impl ChallengeKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cloudflare => "cloudflare",
            Self::DdosGuard => "ddos-guard",
            Self::Generic => "generic",
        }
    }
}

/// Inspects HTTP status, headers, and a bounded body prefix to detect anti-bot interstitials.
#[must_use]
pub fn detect_challenge(
    status: u16,
    headers: &HeaderMap,
    body_prefix: &str,
) -> Option<ChallengeKind> {
    if headers
        .get("cf-mitigated")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("challenge"))
    {
        return Some(ChallengeKind::Cloudflare);
    }

    let server = headers
        .get(reqwest::header::SERVER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if (status == 403 || status == 503) && server.contains("cloudflare") {
        return Some(ChallengeKind::Cloudflare);
    }
    if (status == 403 || status == 503) && server.contains("ddos-guard") {
        return Some(ChallengeKind::DdosGuard);
    }

    let content_type = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.is_empty() && !content_type.contains("html") {
        return None;
    }

    let limit = body_prefix.len().min(CHALLENGE_INSPECT_LIMIT);
    let mut end = limit;
    while end > 0 && !body_prefix.is_char_boundary(end) {
        end -= 1;
    }
    let lower = body_prefix[..end].to_ascii_lowercase();

    for marker in [
        "cf-chl-",
        "<title>just a moment",
        "cloudflare ray id",
        "attention required! | cloudflare",
        "cf-turnstile",
    ] {
        if lower.contains(marker) {
            return Some(ChallengeKind::Cloudflare);
        }
    }

    if lower.contains("cdn-cgi/challenge-platform")
        && (!(200..300).contains(&status) || lower.contains("window._cf_chl_opt"))
    {
        return Some(ChallengeKind::Cloudflare);
    }

    if lower.contains("ddos-guard") || lower.contains("check.ddos-guard.net") {
        return Some(ChallengeKind::DdosGuard);
    }

    if lower.contains("wsidchk") || lower.contains("one moment, please") {
        return Some(ChallengeKind::Generic);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{CONTENT_TYPE, HeaderValue, SERVER};

    #[test]
    fn detects_cf_mitigated_and_server_headers() {
        let mut h = HeaderMap::new();
        h.insert("CF-Mitigated", HeaderValue::from_static("challenge"));
        assert_eq!(
            detect_challenge(403, &h, ""),
            Some(ChallengeKind::Cloudflare)
        );

        let mut h2 = HeaderMap::new();
        h2.insert(SERVER, HeaderValue::from_static("cloudflare"));
        assert_eq!(
            detect_challenge(503, &h2, ""),
            Some(ChallengeKind::Cloudflare)
        );
        assert_eq!(detect_challenge(200, &h2, "<html>ok</html>"), None);
    }

    #[test]
    fn distinguishes_ordinary_200_challenge_platform_script_from_managed_challenge() {
        let mut h = HeaderMap::new();
        h.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );

        let benign = "<script src=\"/cdn-cgi/challenge-platform/scripts/jsd/main.js\"></script>";
        assert_eq!(detect_challenge(200, &h, benign), None);
        assert_eq!(
            detect_challenge(403, &h, benign),
            Some(ChallengeKind::Cloudflare)
        );

        let managed = "<script>window._cf_chl_opt={};</script><script src=\"/cdn-cgi/challenge-platform/h/b/orchestrate\"></script>";
        assert_eq!(
            detect_challenge(200, &h, managed),
            Some(ChallengeKind::Cloudflare)
        );
    }

    #[test]
    fn detects_ddos_guard_and_wsidchk_and_skips_json() {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("text/html"));
        assert_eq!(
            detect_challenge(200, &h, "<title>Just a moment...</title>"),
            Some(ChallengeKind::Cloudflare)
        );
        assert_eq!(
            detect_challenge(
                200,
                &h,
                "<script src=\"https://check.ddos-guard.net/check.js\">"
            ),
            Some(ChallengeKind::DdosGuard)
        );
        assert_eq!(
            detect_challenge(200, &h, "form action=\"/wsidchk\""),
            Some(ChallengeKind::Generic)
        );
        assert_eq!(
            detect_challenge(200, &h, "<html><body>One moment, please...</body></html>"),
            Some(ChallengeKind::Generic)
        );

        let mut json_h = HeaderMap::new();
        json_h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        assert_eq!(
            detect_challenge(200, &json_h, "{\"title\":\"Just a moment\"}"),
            None
        );
    }
}
