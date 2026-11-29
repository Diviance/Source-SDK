//! Thread-safe cookie and browser identity persistence (`state/antibot.json`).

use chrono::Utc;
use cookie::Cookie;
use mv_ext_sdk::{SdkError, SdkResult};
use reqwest::header::{HeaderMap, SET_COOKIE};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tracing::warn;
use url::Url;

const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StoredCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    #[serde(default)]
    secure: bool,
    #[serde(default)]
    expires_epoch_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedState {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_agent: Option<String>,
    #[serde(default)]
    cookies: Vec<StoredCookie>,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            user_agent: None,
            cookies: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct InnerState {
    state: PersistedState,
    generation: u64,
}

/// Persists cookies and solved User-Agent across requests and worker restarts.
#[derive(Debug, Clone)]
pub struct SessionStore {
    path: Option<PathBuf>,
    inner: Arc<RwLock<InnerState>>,
}

impl SessionStore {
    pub fn load_or_new(path: Option<PathBuf>) -> SdkResult<Self> {
        let path = path.filter(|p| !p.as_os_str().is_empty());
        let Some(ref file_path) = path else {
            return Ok(Self {
                path: None,
                inner: Arc::new(RwLock::new(InnerState::default())),
            });
        };

        let state = match fs::read(file_path) {
            Ok(bytes) => {
                let parsed: PersistedState = serde_json::from_slice(&bytes).map_err(|e| {
                    SdkError::InvalidArgument(format!(
                        "corrupt session state '{}': {e}",
                        file_path.display()
                    ))
                })?;
                if parsed.version != STATE_VERSION {
                    return Err(SdkError::InvalidArgument(format!(
                        "unsupported session state version {}",
                        parsed.version
                    )));
                }
                parsed
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => PersistedState::default(),
            Err(e) => return Err(SdkError::Io(e)),
        };

        let generation = if state.user_agent.is_some() || !state.cookies.is_empty() {
            1
        } else {
            0
        };

        Ok(Self {
            path,
            inner: Arc::new(RwLock::new(InnerState { state, generation })),
        })
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
    }

    #[must_use]
    pub fn user_agent(&self) -> Option<String> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state
            .user_agent
            .clone()
    }

    /// Formats the `Cookie` header value for `target_url`, filtering by domain, path, secure, and expiry.
    #[must_use]
    pub fn cookie_header_for(&self, target_url: &Url) -> Option<String> {
        let host = target_url.host_str()?.to_ascii_lowercase();
        let req_path = if target_url.path().is_empty() {
            "/"
        } else {
            target_url.path()
        };
        let is_https = target_url.scheme().eq_ignore_ascii_case("https");
        let now_ms = Utc::now().timestamp_millis();

        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut pairs: Vec<String> = Vec::new();
        for c in &guard.state.cookies {
            if c.secure && !is_https {
                continue;
            }
            if let Some(exp) = c.expires_epoch_ms
                && exp <= now_ms
            {
                continue;
            }
            if !domain_matches(&host, &c.domain) {
                continue;
            }
            if !path_matches(req_path, &c.path) {
                continue;
            }
            pairs.push(format!("{}={}", c.name, c.value));
        }

        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }

    pub fn set_cookie(&self, domain: &str, name: &str, value: &str) {
        let domain_norm = normalize_cookie_domain(domain);
        if domain_norm.is_empty() || name.trim().is_empty() {
            return;
        }
        let cookie = StoredCookie {
            name: name.trim().to_owned(),
            value: value.to_owned(),
            domain: domain_norm,
            path: "/".to_owned(),
            secure: false,
            expires_epoch_ms: None,
        };
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        upsert_cookie(&mut guard.state.cookies, cookie);
        guard.generation += 1;
        if let Some(path) = self.path.as_deref()
            && let Err(e) = persist_atomic(path, &guard.state)
        {
            warn!(error = %e, path = %path.display(), "failed to persist session state");
        }
    }

    pub fn ingest_set_cookie_headers(&self, target_url: &Url, headers: &HeaderMap) {
        let Some(host) = target_url.host_str().map(str::to_ascii_lowercase) else {
            return;
        };
        let mut parsed_cookies = Vec::new();
        for raw_val in headers.get_all(SET_COOKIE) {
            let Ok(raw_str) = raw_val.to_str() else {
                continue;
            };
            let Ok(parsed) = Cookie::parse(raw_str) else {
                continue;
            };
            let domain = match parsed.domain() {
                Some(raw_dom) => {
                    let norm = normalize_cookie_domain(raw_dom);
                    if norm.is_empty() || !domain_matches(&host, &norm) {
                        continue;
                    }
                    norm
                }
                None => host.clone(),
            };
            let path = parsed
                .path()
                .filter(|p| !p.is_empty())
                .unwrap_or("/")
                .to_owned();
            let expires_epoch_ms = parsed.expires_datetime().map(|dt| {
                dt.unix_timestamp()
                    .saturating_mul(1000)
                    .saturating_add(i64::from(dt.millisecond()))
            });
            parsed_cookies.push(StoredCookie {
                name: parsed.name().to_owned(),
                value: parsed.value().to_owned(),
                domain,
                path,
                secure: parsed.secure().unwrap_or(false),
                expires_epoch_ms,
            });
        }

        if parsed_cookies.is_empty() {
            return;
        }

        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for c in parsed_cookies {
            upsert_cookie(&mut guard.state.cookies, c);
        }
        guard.generation += 1;
        if let Some(path) = self.path.as_deref()
            && let Err(e) = persist_atomic(path, &guard.state)
        {
            warn!(error = %e, path = %path.display(), "failed to persist session state");
        }
    }

    /// Applies solved cookies and browser User-Agent from `HostServices.SolveAntiBot`.
    pub fn apply_solution(
        &self,
        target_url: &Url,
        cookies: &HashMap<String, String>,
        user_agent: &str,
    ) -> SdkResult<()> {
        let host = target_url
            .host_str()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();

        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (name, value) in cookies {
            if name.trim().is_empty() || host.is_empty() {
                continue;
            }
            upsert_cookie(
                &mut guard.state.cookies,
                StoredCookie {
                    name: name.trim().to_owned(),
                    value: value.clone(),
                    domain: host.clone(),
                    path: "/".to_owned(),
                    secure: false,
                    expires_epoch_ms: None,
                },
            );
        }
        let ua = user_agent.trim();
        if !ua.is_empty() {
            guard.state.user_agent = Some(ua.to_owned());
        }
        guard.generation += 1;
        if let Some(path) = self.path.as_deref() {
            persist_atomic(path, &guard.state)?;
        }
        Ok(())
    }
}

fn upsert_cookie(list: &mut Vec<StoredCookie>, update: StoredCookie) {
    if update.name.is_empty() {
        return;
    }
    let now_ms = Utc::now().timestamp_millis();
    let expired = update.expires_epoch_ms.is_some_and(|exp| exp <= now_ms);
    if let Some(idx) = list
        .iter()
        .position(|c| c.name == update.name && c.domain == update.domain && c.path == update.path)
    {
        if expired {
            list.remove(idx);
        } else {
            list[idx] = update;
        }
    } else if !expired {
        list.push(update);
    }
}

fn normalize_cookie_domain(raw: &str) -> String {
    raw.trim().trim_start_matches('.').to_ascii_lowercase()
}

fn domain_matches(host: &str, domain: &str) -> bool {
    let domain = normalize_cookie_domain(domain);
    if domain.is_empty() {
        return false;
    }
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(&domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if cookie_path == "/" {
        return true;
    }
    req_path == cookie_path
        || req_path
            .strip_prefix(cookie_path)
            .is_some_and(|rest| cookie_path.ends_with('/') || rest.starts_with('/'))
}

fn persist_atomic(path: &Path, state: &PersistedState) -> SdkResult<()> {
    let parent = path.parent().ok_or_else(|| {
        SdkError::InvalidArgument(format!("session path '{}' has no parent", path.display()))
    })?;
    fs::create_dir_all(parent)?;

    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("session"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let json = serde_json::to_vec_pretty(state)
        .map_err(|e| SdkError::InvalidArgument(format!("encode session state: {e}")))?;

    let mut file = File::create(&tmp_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(&json)?;
    file.sync_all()?;
    drop(file);

    fs::rename(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;
    use tempfile::tempdir;

    #[test]
    fn persists_atomically_with_0600_and_reloads() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("antibot.json");
        let store = SessionStore::load_or_new(Some(path.clone())).unwrap();
        let url = Url::parse("https://sub.example.com/series/abc").unwrap();

        store
            .apply_solution(
                &url,
                &HashMap::from([("cf_clearance".to_owned(), "ok123".to_owned())]),
                "Mozilla/5.0 Solved",
            )
            .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let reloaded = SessionStore::load_or_new(Some(path)).unwrap();
        assert_eq!(reloaded.user_agent().as_deref(), Some("Mozilla/5.0 Solved"));
        assert_eq!(
            reloaded.cookie_header_for(&url).as_deref(),
            Some("cf_clearance=ok123")
        );
    }

    #[test]
    fn ingests_set_cookie_and_respects_domain_path_and_expiry() {
        let store = SessionStore::load_or_new(None).unwrap();
        let url = Url::parse("https://manga.example.com/series/1").unwrap();
        let mut headers = HeaderMap::new();
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("sid=abc; Domain=.example.com; Path=/series; Secure"),
        );
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("evil=x; Domain=other.com; Path=/"),
        );
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("old=gone; Expires=Thu, 01 Jan 1970 00:00:00 GMT"),
        );
        store.ingest_set_cookie_headers(&url, &headers);

        assert_eq!(store.cookie_header_for(&url).as_deref(), Some("sid=abc"));
        let http_url = Url::parse("http://manga.example.com/series/1").unwrap();
        assert_eq!(store.cookie_header_for(&http_url), None);
        let other_path = Url::parse("https://manga.example.com/other").unwrap();
        assert_eq!(store.cookie_header_for(&other_path), None);
    }
}
