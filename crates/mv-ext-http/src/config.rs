//! HTTP client configuration and rate-limiting options.

use governor::Quota;
use mv_ext_sdk::{SdkError, SdkResult};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;
use url::Url;

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    pub requests_per_second: NonZeroU32,
    pub burst: NonZeroU32,
    quota: Quota,
}

impl RateLimitConfig {
    #[must_use]
    pub fn per_second(rps: NonZeroU32) -> Self {
        Self::per_second_with_burst(rps, rps)
    }

    #[must_use]
    pub fn per_second_with_burst(rps: NonZeroU32, burst: NonZeroU32) -> Self {
        Self {
            requests_per_second: rps,
            burst,
            quota: Quota::per_second(rps).allow_burst(burst),
        }
    }

    /// Configures a rate limit of `burst` requests per `period` (useful for `< 1 req/s`).
    #[must_use]
    pub fn per_period(period: Duration, burst: NonZeroU32) -> Self {
        let replenish = period.checked_div(burst.get()).unwrap_or(period);
        let quota = Quota::with_period(replenish.max(Duration::from_millis(1)))
            .unwrap_or_else(|| Quota::per_second(NonZeroU32::MIN))
            .allow_burst(burst);
        let rps = NonZeroU32::new((1.0 / replenish.as_secs_f64().max(0.001)).ceil() as u32)
            .unwrap_or(NonZeroU32::MIN);
        Self {
            requests_per_second: rps,
            burst,
            quota,
        }
    }

    #[must_use]
    pub fn quota(&self) -> Quota {
        self.quota
    }
}

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub base_url: Url,
    pub user_agent: String,
    pub default_headers: Vec<(String, String)>,
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub rate_limit: Option<RateLimitConfig>,
    pub antibot_enabled: bool,
    pub allowed_antibot_hosts: Vec<String>,
    pub antibot_bootstrap_url: Option<Url>,
    pub antibot_timeout_ms: i64,
    pub state_file: Option<PathBuf>,
    pub max_body_bytes: usize,
    pub max_retries: u32,
}

impl HttpConfig {
    pub fn new(base_url: &str) -> SdkResult<Self> {
        let parsed = Url::parse(base_url.trim()).map_err(|e| {
            SdkError::InvalidArgument(format!("invalid base_url '{base_url}': {e}"))
        })?;
        if parsed.host_str().is_none() || !matches!(parsed.scheme(), "http" | "https") {
            return Err(SdkError::InvalidArgument(format!(
                "base_url must be http(s) with host: '{base_url}'"
            )));
        }
        Ok(Self {
            base_url: parsed,
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            default_headers: Vec::new(),
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(15),
            rate_limit: None,
            antibot_enabled: false,
            allowed_antibot_hosts: Vec::new(),
            antibot_bootstrap_url: None,
            antibot_timeout_ms: 60_000,
            state_file: None,
            max_body_bytes: 16 * 1024 * 1024,
            max_retries: 2,
        })
    }

    #[must_use]
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = ua.into();
        self
    }

    #[must_use]
    pub fn default_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.default_headers.push((name.into(), value.into()));
        self
    }

    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[must_use]
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    #[must_use]
    pub fn rate_limit(mut self, rate_limit: RateLimitConfig) -> Self {
        self.rate_limit = Some(rate_limit);
        self
    }

    #[must_use]
    pub fn antibot(mut self, enabled: bool) -> Self {
        self.antibot_enabled = enabled;
        self
    }

    #[must_use]
    pub fn allowed_antibot_hosts(
        mut self,
        hosts: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Self {
        self.allowed_antibot_hosts = hosts
            .into_iter()
            .filter_map(|raw| normalize_host(raw.as_ref()))
            .collect();
        self
    }

    #[must_use]
    pub fn antibot_bootstrap_url(mut self, url: &str) -> Self {
        self.antibot_bootstrap_url = Url::parse(url.trim()).ok();
        self
    }

    #[must_use]
    pub fn antibot_timeout_ms(mut self, timeout_ms: i64) -> Self {
        self.antibot_timeout_ms = timeout_ms;
        self
    }

    #[must_use]
    pub fn state_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_file = Some(path.into());
        self
    }

    #[must_use]
    pub fn max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes;
        self
    }

    #[must_use]
    pub fn max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }

    pub(crate) fn effective_allowed_hosts(&self) -> Vec<String> {
        if !self.allowed_antibot_hosts.is_empty() {
            return self.allowed_antibot_hosts.clone();
        }
        self.base_url
            .host_str()
            .map(|h| vec![h.to_ascii_lowercase()])
            .unwrap_or_default()
    }
}

pub(crate) fn normalize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(u) = Url::parse(trimmed)
        && let Some(h) = u.host_str()
    {
        return Some(h.to_ascii_lowercase());
    }
    if let Ok(u) = Url::parse(&format!("https://{trimmed}"))
        && let Some(h) = u.host_str()
    {
        return Some(h.to_ascii_lowercase());
    }
    None
}
