//! Rate-limited HTTP client with reverse `HostServices` anti-bot bridge and diagnostic errors.

use crate::challenge::{ChallengeKind, detect_challenge};
use crate::config::HttpConfig;
use crate::response::HttpResponse;
use crate::session::SessionStore;
use bytes::{Bytes, BytesMut};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use governor::RateLimiter;
use governor::clock::DefaultClock;
use governor::state::{InMemoryState, NotKeyed};
use mv_ext_sdk::{
    DiagnosticErrorBuilder, ImageBoxStream, MAX_IMAGE_CHUNK, RequestCtx, SdkError, SdkResult,
    image_stream_channel, send_data, send_metadata, v2,
};
use reqwest::Method;
use reqwest::header::{
    CONTENT_TYPE, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION, RETRY_AFTER, USER_AGENT,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use url::Url;

type DirectLimiter = RateLimiter<NotKeyed, InMemoryState, DefaultClock>;

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Bytes>,
    pub content_type: Option<String>,
    pub allow_antibot: bool,
    pub allow_error_status: bool,
}

impl HttpRequest {
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            content_type: None,
            allow_antibot: true,
            allow_error_status: false,
        }
    }

    #[must_use]
    pub fn post(url: impl Into<String>, body: impl Into<Bytes>, content_type: &str) -> Self {
        Self {
            method: Method::POST,
            url: url.into(),
            headers: Vec::new(),
            body: Some(body.into()),
            content_type: Some(content_type.to_owned()),
            allow_antibot: true,
            allow_error_status: false,
        }
    }

    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    #[must_use]
    pub fn allow_antibot(mut self, allow: bool) -> Self {
        self.allow_antibot = allow;
        self
    }

    #[must_use]
    pub fn allow_error_status(mut self, allow: bool) -> Self {
        self.allow_error_status = allow;
        self
    }
}

/// Shared rate-limited HTTP client with cookie/UA persistence and `HostServices` anti-bot solving.
pub struct MvHttpClient {
    http: reqwest::Client,
    cfg: HttpConfig,
    allowed_hosts: Vec<String>,
    limiter: Option<Arc<DirectLimiter>>,
    session: SessionStore,
    solve_lock: Arc<Mutex<()>>,
}

impl MvHttpClient {
    pub fn new(cfg: HttpConfig) -> SdkResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .connect_timeout(cfg.connect_timeout)
            .build()
            .map_err(|e| SdkError::Transport(format!("build HTTP client: {e}")))?;

        let limiter = cfg
            .rate_limit
            .as_ref()
            .map(|rl| Arc::new(RateLimiter::direct(rl.quota())));
        let allowed_hosts = cfg.effective_allowed_hosts();
        let session = SessionStore::load_or_new(cfg.state_file.clone())?;

        Ok(Self {
            http,
            cfg,
            allowed_hosts,
            limiter,
            session,
            solve_lock: Arc::new(Mutex::new(())),
        })
    }

    /// Convenience constructor that stores `antibot.json` inside `state_dir` when `cfg.state_file` is unset.
    pub fn with_state_dir(mut cfg: HttpConfig, state_dir: Option<&Path>) -> SdkResult<Self> {
        if cfg.state_file.is_none()
            && let Some(dir) = state_dir
        {
            cfg.state_file = Some(dir.join("antibot.json"));
        }
        Self::new(cfg)
    }

    #[must_use]
    pub fn base_url(&self) -> &Url {
        &self.cfg.base_url
    }

    #[must_use]
    pub fn config(&self) -> &HttpConfig {
        &self.cfg
    }

    #[must_use]
    pub fn session(&self) -> &SessionStore {
        &self.session
    }

    /// Resolves a relative path or URL against `base_url`.
    #[must_use]
    pub fn resolve_url(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(abs) = Url::parse(trimmed) {
            return Some(abs.to_string());
        }
        self.cfg.base_url.join(trimmed).ok().map(|u| u.to_string())
    }

    pub async fn get(&self, ctx: &RequestCtx, url: &str) -> SdkResult<HttpResponse> {
        self.send(ctx, HttpRequest::get(url)).await
    }

    pub async fn get_with_headers(
        &self,
        ctx: &RequestCtx,
        url: &str,
        headers: &[(&str, &str)],
    ) -> SdkResult<HttpResponse> {
        let mut req = HttpRequest::get(url);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.send(ctx, req).await
    }

    pub async fn post_form(
        &self,
        ctx: &RequestCtx,
        url: &str,
        form: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> SdkResult<HttpResponse> {
        let encoded = {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in form {
                ser.append_pair(k, v);
            }
            ser.finish()
        };
        let mut req = HttpRequest::post(url, encoded, "application/x-www-form-urlencoded");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.send(ctx, req).await
    }

    pub async fn post_json<B: Serialize + Sync>(
        &self,
        ctx: &RequestCtx,
        url: &str,
        body: &B,
        headers: &[(&str, &str)],
    ) -> SdkResult<HttpResponse> {
        let raw = serde_json::to_vec(body)
            .map_err(|e| SdkError::InvalidArgument(format!("serialize JSON request: {e}")))?;
        let mut req = HttpRequest::post(url, raw, "application/json");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.send(ctx, req).await
    }

    pub async fn get_json<T: DeserializeOwned>(
        &self,
        ctx: &RequestCtx,
        url: &str,
        field: &str,
    ) -> SdkResult<T> {
        let resp = self.get(ctx, url).await?;
        resp.json(ctx, field)
    }

    pub async fn post_json_decode<B: Serialize + Sync, T: DeserializeOwned>(
        &self,
        ctx: &RequestCtx,
        url: &str,
        body: &B,
        field: &str,
    ) -> SdkResult<T> {
        let resp = self.post_json(ctx, url, body, &[]).await?;
        resp.json(ctx, field)
    }

    /// Executes an HTTP request with rate limiting, retries, anti-bot bridging, and typed diagnostics.
    pub async fn send(&self, ctx: &RequestCtx, req: HttpRequest) -> SdkResult<HttpResponse> {
        let target_url = self.parse_target_url(&req.url)?;
        let generation = self.session.generation();

        let resp = self.execute_with_retries(ctx, &req, &target_url).await?;

        if let Some(challenge) = detect_challenge(resp.status, &resp.headers, &resp.text()) {
            if req.allow_antibot && self.cfg.antibot_enabled && self.host_allowed(&target_url) {
                return self
                    .solve_or_retry(ctx, &req, &target_url, generation, challenge)
                    .await;
            }
            return Err(self.antibot_error(ctx, &target_url, resp.status, challenge, false, None));
        }

        if !req.allow_error_status && !resp.is_success() {
            return Err(self.classify_http_status(ctx, &resp));
        }

        Ok(resp)
    }

    /// Fetches a binary image over direct HTTP (or bootstrap-solves once on challenge) and streams it.
    pub async fn fetch_image_stream(
        &self,
        ctx: &RequestCtx,
        raw_url: &str,
        referer: Option<&str>,
        extra_headers: &[(&str, &str)],
    ) -> SdkResult<ImageBoxStream> {
        let target_url = self.parse_target_url(raw_url)?;
        let generation = self.session.generation();

        let mut req = HttpRequest::get(target_url.as_str()).allow_error_status(true);
        if let Some(ref_url) = referer.and_then(|r| self.resolve_url(r)) {
            req = req.header("Referer", ref_url);
        }
        req = req.header(
            "Accept",
            "image/avif,image/webp,image/apng,image/*,*/*;q=0.8",
        );
        for (k, v) in extra_headers {
            req = req.header(*k, *v);
        }

        let mut resp = self
            .execute_direct_raw(ctx, &req, &target_url, false)
            .await?;
        let text_preview = String::from_utf8_lossy(&resp.body[..resp.body.len().min(4096)]);
        if let Some(challenge) = detect_challenge(resp.status, &resp.headers, &text_preview) {
            if self.cfg.antibot_enabled && self.host_allowed(&target_url) {
                let _guard = self.solve_lock.lock().await;
                if self.session.generation() == generation {
                    let bootstrap = self.bootstrap_target(&target_url);
                    let _ = self.call_host_solve(ctx, &bootstrap).await?;
                }
                drop(_guard);
                resp = self
                    .execute_direct_raw(ctx, &req, &target_url, false)
                    .await?;
                let retry_preview =
                    String::from_utf8_lossy(&resp.body[..resp.body.len().min(4096)]);
                if let Some(still) = detect_challenge(resp.status, &resp.headers, &retry_preview) {
                    return Err(self.antibot_error(
                        ctx,
                        &target_url,
                        resp.status,
                        still,
                        true,
                        Some("image remained challenged after solving bootstrap URL"),
                    ));
                }
            } else {
                return Err(self.antibot_error(
                    ctx,
                    &target_url,
                    resp.status,
                    challenge,
                    false,
                    None,
                ));
            }
        }

        if !resp.is_success() {
            return Err(self.classify_http_status(ctx, &resp));
        }

        let mime = resolve_image_mime(resp.content_type(), &resp.body).ok_or_else(|| {
            SdkError::from(
                ctx.error(
                    v2::IssueKind::SiteLayoutChanged,
                    "non_image_response",
                    format!(
                        "Expected image bytes but got {}",
                        resp.content_type().unwrap_or("unknown content")
                    ),
                )
                .upstream_status(i32::from(resp.status))
                .context(
                    "url_path",
                    ctx.redactor()
                        .redact_text(&path_and_query(resp.url.as_str())),
                )
                .context("content_type", resp.content_type().unwrap_or("unknown"))
                .build(),
            )
        })?;

        let content_len = i64::try_from(resp.body.len()).unwrap_or(-1);
        let body = resp.body;
        let (tx, stream) = image_stream_channel(16);
        tokio::spawn(async move {
            let meta = v2::ImageMetadata {
                mime,
                content_length: content_len,
                headers: HashMap::new(),
            };
            if !send_metadata(&tx, meta).await {
                return;
            }
            for chunk in body.chunks(MAX_IMAGE_CHUNK) {
                if !send_data(&tx, chunk.to_vec()).await {
                    return;
                }
            }
        });
        Ok(stream)
    }

    /// Runs a lightweight HTTP reachability check for `RunDiagnostics` (`Quick` mode).
    pub async fn probe_reachability(&self, ctx: &RequestCtx, url: &str) -> v2::DiagnosticCheck {
        let started = Instant::now();
        let req = HttpRequest::get(url)
            .allow_antibot(false)
            .allow_error_status(true);
        let target = match self.parse_target_url(url) {
            Ok(u) => u,
            Err(err) => {
                return v2::DiagnosticCheck {
                    name: "reachability".to_owned(),
                    passed: false,
                    summary: format!("Invalid target URL: {err}"),
                    duration_ms: started.elapsed().as_millis() as i64,
                    error: diagnostic_from_sdk_error(err),
                };
            }
        };

        match self.execute_direct_raw(ctx, &req, &target, false).await {
            Ok(resp) => {
                let duration_ms = started.elapsed().as_millis() as i64;
                if let Some(ch) = detect_challenge(resp.status, &resp.headers, &resp.text()) {
                    let err = self.antibot_error(ctx, &target, resp.status, ch, false, None);
                    return v2::DiagnosticCheck {
                        name: "reachability".to_owned(),
                        passed: false,
                        summary: format!(
                            "{} challenged with {} (HTTP {})",
                            target.host_str().unwrap_or("host"),
                            ch.as_str(),
                            resp.status
                        ),
                        duration_ms,
                        error: diagnostic_from_sdk_error(err),
                    };
                }
                if resp.is_success() {
                    v2::DiagnosticCheck {
                        name: "reachability".to_owned(),
                        passed: true,
                        summary: format!(
                            "{} reachable (HTTP {})",
                            target.host_str().unwrap_or("host"),
                            resp.status
                        ),
                        duration_ms,
                        error: None,
                    }
                } else {
                    let err = self.classify_http_status(ctx, &resp);
                    v2::DiagnosticCheck {
                        name: "reachability".to_owned(),
                        passed: false,
                        summary: format!(
                            "{} returned HTTP {}",
                            target.host_str().unwrap_or("host"),
                            resp.status
                        ),
                        duration_ms,
                        error: diagnostic_from_sdk_error(err),
                    }
                }
            }
            Err(err) => v2::DiagnosticCheck {
                name: "reachability".to_owned(),
                passed: false,
                summary: format!(
                    "Failed to reach {}: {err}",
                    target.host_str().unwrap_or("host")
                ),
                duration_ms: started.elapsed().as_millis() as i64,
                error: diagnostic_from_sdk_error(err),
            },
        }
    }

    fn parse_target_url(&self, raw: &str) -> SdkResult<Url> {
        let resolved = self
            .resolve_url(raw)
            .ok_or_else(|| SdkError::InvalidArgument(format!("invalid or empty URL '{raw}'")))?;
        Url::parse(&resolved)
            .map_err(|e| SdkError::InvalidArgument(format!("invalid URL '{raw}': {e}")))
    }

    async fn execute_with_retries(
        &self,
        ctx: &RequestCtx,
        req: &HttpRequest,
        target_url: &Url,
    ) -> SdkResult<HttpResponse> {
        let idempotent = matches!(req.method, Method::GET | Method::HEAD);
        let max_attempts = if idempotent {
            self.cfg.max_retries.saturating_add(1)
        } else {
            1
        };

        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.execute_direct_raw(ctx, req, target_url, true).await {
                Ok(resp) => {
                    if idempotent && (500..=599).contains(&resp.status) && attempt < max_attempts {
                        tokio::time::sleep(Duration::from_millis(150 * u64::from(attempt))).await;
                        continue;
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    if idempotent && is_retryable_diag(&err) && attempt < max_attempts {
                        tokio::time::sleep(Duration::from_millis(150 * u64::from(attempt))).await;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    async fn execute_direct_raw(
        &self,
        ctx: &RequestCtx,
        req: &HttpRequest,
        target_url: &Url,
        enforce_body_limit: bool,
    ) -> SdkResult<HttpResponse> {
        if let Some(limiter) = &self.limiter {
            limiter.until_ready().await;
        }

        let mut headers = HeaderMap::new();
        for (k, v) in &self.cfg.default_headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                headers.insert(name, val);
            }
        }
        let ua = self
            .session
            .user_agent()
            .filter(|_| self.host_allowed(target_url))
            .unwrap_or_else(|| self.cfg.user_agent.clone());
        if let Ok(val) = HeaderValue::from_str(&ua) {
            headers.insert(USER_AGENT, val);
        }

        for (k, v) in &req.headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                headers.insert(name, val);
            }
        }

        if !headers.contains_key(COOKIE)
            && let Some(cookie_hdr) = self.session.cookie_header_for(target_url)
            && let Ok(val) = HeaderValue::from_str(&cookie_hdr)
        {
            headers.insert(COOKIE, val);
        }

        if let Some(ct) = &req.content_type
            && !headers.contains_key(CONTENT_TYPE)
            && let Ok(val) = HeaderValue::from_str(ct)
        {
            headers.insert(CONTENT_TYPE, val);
        }

        let mut builder = self
            .http
            .request(req.method.clone(), target_url.clone())
            .headers(headers);
        if let Some(body) = &req.body {
            builder = builder.body(body.clone());
        }

        let response = builder
            .send()
            .await
            .map_err(|e| self.classify_transport_error(ctx, target_url, &e))?;

        let status = response.status().as_u16();
        let final_url = response.url().clone();
        let resp_headers = response.headers().clone();

        if self.host_changed_unexpectedly(target_url, &final_url) && !self.host_allowed(&final_url)
        {
            // Only flag unexpected cross-host redirect if it fails or looks suspicious;
            // still record cookies against final_url if allowed.
        }
        self.session
            .ingest_set_cookie_headers(&final_url, &resp_headers);

        let limit = if enforce_body_limit {
            self.cfg.max_body_bytes
        } else {
            64 * 1024 * 1024
        };
        let mut buf = BytesMut::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk =
                chunk_res.map_err(|e| self.classify_transport_error(ctx, target_url, &e))?;
            if buf.len().saturating_add(chunk.len()) > limit {
                return Err(SdkError::from(
                    ctx.error(
                        v2::IssueKind::UpstreamServerError,
                        "response_too_large",
                        format!("Upstream response exceeded {limit} byte limit"),
                    )
                    .upstream_status(i32::from(status))
                    .context(
                        "url_path",
                        ctx.redactor()
                            .redact_text(&path_and_query(final_url.as_str())),
                    )
                    .build(),
                ));
            }
            buf.extend_from_slice(&chunk);
        }

        let body = buf.freeze();
        ctx.record_upstream(1, i64::try_from(body.len()).unwrap_or(i64::MAX));

        Ok(HttpResponse {
            status,
            url: final_url,
            headers: resp_headers,
            body,
        })
    }

    async fn solve_or_retry(
        &self,
        ctx: &RequestCtx,
        req: &HttpRequest,
        target_url: &Url,
        generation: u64,
        challenge: ChallengeKind,
    ) -> SdkResult<HttpResponse> {
        let _guard = self.solve_lock.lock().await;
        if self.session.generation() != generation {
            let replayed = self.execute_direct_raw(ctx, req, target_url, true).await?;
            if let Some(ch) = detect_challenge(replayed.status, &replayed.headers, &replayed.text())
            {
                return Err(self.antibot_error(
                    ctx,
                    target_url,
                    replayed.status,
                    ch,
                    true,
                    Some("challenge persisted after sibling solve"),
                ));
            }
            if !req.allow_error_status && !replayed.is_success() {
                return Err(self.classify_http_status(ctx, &replayed));
            }
            return Ok(replayed);
        }

        let solve_target = if req.method == Method::GET {
            target_url.clone()
        } else {
            self.bootstrap_target(target_url)
        };

        let solved = match self.call_host_solve(ctx, &solve_target).await {
            Ok(s) => s,
            Err(err) => {
                return Err(err);
            }
        };

        if req.method == Method::GET
            && !solved.body.is_empty()
            && (200..300).contains(&solved.status)
        {
            let final_url = Url::parse(&solved.final_url).unwrap_or_else(|_| target_url.clone());
            if !self.host_allowed(&final_url) {
                return Err(self.antibot_error(
                    ctx,
                    target_url,
                    solved.status as u16,
                    challenge,
                    true,
                    Some("solver redirected outside allowed_hosts"),
                ));
            }
            let mut headers = HeaderMap::new();
            for (k, v) in &solved.headers {
                if k.eq_ignore_ascii_case("content-encoding")
                    || k.eq_ignore_ascii_case("content-length")
                    || k.eq_ignore_ascii_case("transfer-encoding")
                {
                    continue;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(v),
                ) {
                    headers.insert(name, val);
                }
            }
            if !headers.contains_key(CONTENT_TYPE) {
                headers.insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                );
            }
            return Ok(HttpResponse {
                status: solved.status as u16,
                url: final_url,
                headers,
                body: Bytes::from(solved.body),
            });
        }

        let replayed = self.execute_direct_raw(ctx, req, target_url, true).await?;
        if let Some(ch) = detect_challenge(replayed.status, &replayed.headers, &replayed.text()) {
            return Err(self.antibot_error(
                ctx,
                target_url,
                replayed.status,
                ch,
                true,
                Some("request remained challenged after anti-bot solve"),
            ));
        }
        if !req.allow_error_status && !replayed.is_success() {
            return Err(self.classify_http_status(ctx, &replayed));
        }
        Ok(replayed)
    }

    async fn call_host_solve(
        &self,
        ctx: &RequestCtx,
        solve_target: &Url,
    ) -> SdkResult<v2::AntiBotSolveResponse> {
        let Some(host_client) = ctx.host_services().await? else {
            return Err(SdkError::from(
                ctx.error(
                    v2::IssueKind::DependencyMissing,
                    "antibot_host_unavailable",
                    "Anti-bot challenge encountered, but HostServices socket is not configured",
                )
                .remediation("Enable and configure Anti-Bot settings in MangaVault")
                .context("dependency", "flaresolverr")
                .context("probe_error", "MANGAVAULT_HOST_SOCK not set")
                .build(),
            ));
        };

        let mut hdrs = HashMap::new();
        for (k, v) in &self.cfg.default_headers {
            hdrs.insert(k.clone(), v.clone());
        }
        let solved = host_client
            .solve_antibot(v2::AntiBotSolveRequest {
                extension_id: ctx.env().extension_id.clone().unwrap_or_default(),
                source_id: ctx.source_id().to_owned(),
                url: solve_target.to_string(),
                method: "GET".to_owned(),
                headers: hdrs,
                body: None,
                timeout_ms: self.cfg.antibot_timeout_ms,
            })
            .await?;

        self.session
            .apply_solution(solve_target, &solved.cookies, &solved.user_agent)?;
        Ok(solved)
    }

    fn bootstrap_target(&self, target_url: &Url) -> Url {
        if let Some(boot) = &self.cfg.antibot_bootstrap_url
            && boot.host_str() == target_url.host_str()
        {
            return boot.clone();
        }
        let mut root = target_url.clone();
        root.set_path("/");
        root.set_query(None);
        root.set_fragment(None);
        root
    }

    fn host_allowed(&self, url: &Url) -> bool {
        let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
            return false;
        };
        self.allowed_hosts.iter().any(|allowed| {
            host == *allowed
                || (host.len() > allowed.len()
                    && host.ends_with(allowed)
                    && host.as_bytes()[host.len() - allowed.len() - 1] == b'.')
        })
    }

    fn host_changed_unexpectedly(&self, orig: &Url, final_url: &Url) -> bool {
        match (orig.host_str(), final_url.host_str()) {
            (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
            _ => false,
        }
    }

    fn antibot_error(
        &self,
        ctx: &RequestCtx,
        url: &Url,
        status: u16,
        challenge: ChallengeKind,
        solver_attempted: bool,
        solver_error: Option<&str>,
    ) -> SdkError {
        let mut builder = ctx
            .error(
                v2::IssueKind::AntibotChallenge,
                "challenge_detected",
                format!(
                    "Blocked by {} challenge (HTTP {status})",
                    challenge.as_str()
                ),
            )
            .remediation("Configure Anti-Bot solver or retry solving challenge")
            .retryable(true)
            .upstream_status(i32::from(status))
            .context("challenge_provider", challenge.as_str())
            .context("http_status", status.to_string())
            .context("solver_attempted", solver_attempted.to_string())
            .context(
                "url_path",
                ctx.redactor().redact_text(&path_and_query(url.as_str())),
            );
        if let Some(err_msg) = solver_error {
            builder = builder.context("solver_error", err_msg);
        }
        SdkError::from(builder.build())
    }

    fn classify_http_status(&self, ctx: &RequestCtx, resp: &HttpResponse) -> SdkError {
        let status = resp.status;
        let url_path = ctx
            .redactor()
            .redact_text(&path_and_query(resp.url.as_str()));

        let builder: DiagnosticErrorBuilder = match status {
            429 => {
                let retry_after_ms = parse_retry_after_ms(&resp.headers).unwrap_or(5000);
                ctx.error(
                    v2::IssueKind::RateLimited,
                    "http_429",
                    format!(
                        "Rate limited by site (HTTP 429); backing off for {}s",
                        (retry_after_ms / 1000).max(1)
                    ),
                )
                .remediation("Pause downloads briefly or lower request rate")
                .retryable(true)
                .retry_after_ms(retry_after_ms)
                .upstream_status(429)
                .context("http_status", "429")
                .context("retry_after_ms", retry_after_ms.to_string())
                .context("url_path", url_path)
            }
            401 | 403 => ctx
                .error(
                    v2::IssueKind::AuthExpired,
                    if status == 401 {
                        "http_401"
                    } else {
                        "http_403"
                    },
                    format!("Upstream rejected access or credentials (HTTP {status})"),
                )
                .remediation("Check account credentials or session cookies in extension settings")
                .upstream_status(i32::from(status))
                .context("http_status", status.to_string())
                .context("url_path", url_path),
            404 | 410 => ctx
                .error(
                    v2::IssueKind::ContentUnavailable,
                    if status == 404 {
                        "http_404"
                    } else {
                        "http_410"
                    },
                    format!("Requested resource is unavailable upstream (HTTP {status})"),
                )
                .upstream_status(i32::from(status))
                .context("http_status", status.to_string())
                .context("url_path", url_path),
            500..=599 => ctx
                .error(
                    v2::IssueKind::UpstreamServerError,
                    "http_5xx",
                    format!("Upstream website returned HTTP {status}"),
                )
                .remediation("Upstream site outage or transient failure; retry later")
                .retryable(true)
                .upstream_status(i32::from(status))
                .context("http_status", status.to_string())
                .context("url_path", url_path),
            _ => ctx
                .error(
                    v2::IssueKind::UpstreamServerError,
                    "http_unexpected_status",
                    format!("Upstream returned unexpected HTTP {status}"),
                )
                .upstream_status(i32::from(status))
                .context("http_status", status.to_string())
                .context("url_path", url_path),
        };

        SdkError::from(builder.build())
    }

    fn classify_transport_error(
        &self,
        ctx: &RequestCtx,
        target_url: &Url,
        err: &reqwest::Error,
    ) -> SdkError {
        let msg = format_error_chain(err);
        let lower = msg.to_ascii_lowercase();
        let url_path = ctx
            .redactor()
            .redact_text(&path_and_query(target_url.as_str()));

        let looks_dns_or_tls = lower.contains("dns")
            || lower.contains("resolve")
            || lower.contains("name resolution")
            || lower.contains("lookup address")
            || lower.contains("name or service not known")
            || lower.contains("nodename nor servname")
            || lower.contains("certificate")
            || lower.contains("tls")
            || lower.contains("ssl");

        if looks_dns_or_tls {
            return SdkError::from(
                ctx.error(
                    v2::IssueKind::DomainChanged,
                    "dns_or_tls_error",
                    format!(
                        "Configured host '{}' failed DNS/TLS handshake",
                        target_url.host_str().unwrap_or("unknown")
                    ),
                )
                .remediation("Switch mirror or verify configured domain in extension settings")
                .context(
                    "configured_host",
                    target_url.host_str().unwrap_or("unknown"),
                )
                .context("tls_or_dns_error", ctx.redactor().redact_text(&msg))
                .context("url_path", url_path)
                .build(),
            );
        }

        if let Some(status) = err.status()
            && status.as_u16() == 301
            && let Some(loc) = err.url().and_then(|u| u.host_str())
        {
            return SdkError::from(
                ctx.error(
                    v2::IssueKind::DomainChanged,
                    "redirect_error",
                    format!("Unexpected redirect to '{loc}'"),
                )
                .context("resolved_host", loc)
                .context("url_path", url_path)
                .build(),
            );
        }

        let code = if err.is_timeout() {
            "request_timeout"
        } else {
            "transport_error"
        };
        let mut builder = ctx
            .error(
                v2::IssueKind::UpstreamServerError,
                code,
                format!("HTTP transport error: {}", ctx.redactor().redact_text(&msg)),
            )
            .remediation("Check upstream availability and retry")
            .retryable(true)
            .context("url_path", url_path);
        if err.is_timeout() {
            builder = builder.context("timeout_ms", self.cfg.timeout.as_millis().to_string());
        }
        if err.is_redirect() {
            builder = builder.context("redirect_header", LOCATION.as_str());
        }
        SdkError::from(builder.build())
    }
}

/// Formats an error together with its nested `source()` chain, skipping empty or duplicate parts.
fn format_error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut cur = err.source();
    while let Some(src) = cur {
        let part = src.to_string();
        if !part.is_empty() && !out.contains(&part) {
            if !out.is_empty() {
                out.push_str(": ");
            }
            out.push_str(&part);
        }
        cur = src.source();
    }
    out
}

/// Extracts `path?query` from a URL string (never includes scheme/host/userinfo).
#[must_use]
pub fn path_and_query(raw: &str) -> String {
    if let Ok(u) = Url::parse(raw) {
        return match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_owned(),
        };
    }
    raw.split('#').next().unwrap_or(raw).to_owned()
}

fn parse_retry_after_ms(headers: &HeaderMap) -> Option<i64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(raw) {
        let diff = dt.with_timezone(&Utc).signed_duration_since(Utc::now());
        return Some(diff.num_milliseconds().max(0));
    }
    None
}

fn is_retryable_diag(err: &SdkError) -> bool {
    match err {
        SdkError::Diagnostic(d) => {
            d.retryable && d.kind == v2::IssueKind::UpstreamServerError as i32
        }
        _ => false,
    }
}

fn diagnostic_from_sdk_error(err: SdkError) -> Option<v2::DiagnosticError> {
    match err {
        SdkError::Diagnostic(d) => Some(*d),
        _ => None,
    }
}

/// Resolves image MIME type from HTTP `Content-Type` and magic bytes.
#[must_use]
pub fn resolve_image_mime(content_type: Option<&str>, bytes: &[u8]) -> Option<String> {
    let sniffed = sniff_image_mime(bytes);
    if let Some(ct) = content_type {
        let base = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if base.starts_with("image/") {
            return Some(base);
        }
        if !base.is_empty() && base != "application/octet-stream" && base != "binary/octet-stream" {
            return None;
        }
    }
    sniffed.map(str::to_owned)
}

/// Sniffs common raster image MIME types from leading magic bytes.
#[must_use]
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some("image/jpeg");
    }
    if bytes.len() >= 8 && bytes[0..8] == [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'] {
        return Some("image/png");
    }
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some("image/avif");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_common_image_formats() {
        assert_eq!(
            resolve_image_mime(Some("application/octet-stream"), b"\xFF\xD8\xFF\xE0abc"),
            Some("image/jpeg".to_owned())
        );
        assert_eq!(
            resolve_image_mime(None, b"\x89PNG\r\n\x1a\nrest"),
            Some("image/png".to_owned())
        );
        assert_eq!(
            resolve_image_mime(None, b"RIFF\x00\x00\x00\x00WEBP"),
            Some("image/webp".to_owned())
        );
        assert_eq!(
            resolve_image_mime(None, b"\x00\x00\x00\x1cftypavif"),
            Some("image/avif".to_owned())
        );
        assert_eq!(
            resolve_image_mime(Some("text/html; charset=utf-8"), b"<html>"),
            None
        );
    }

    #[test]
    fn extracts_path_and_query_without_host() {
        assert_eq!(
            path_and_query("https://user:pw@ex.invalid/series/1?page=2&token=abc#frag"),
            "/series/1?page=2&token=abc"
        );
    }

    #[test]
    fn formats_error_chain_with_nested_sources() {
        use std::fmt;

        #[derive(Debug)]
        struct WrappedErr {
            msg: &'static str,
            src: Option<Box<dyn std::error::Error + 'static>>,
        }

        impl fmt::Display for WrappedErr {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.msg)
            }
        }

        impl std::error::Error for WrappedErr {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.src.as_deref()
            }
        }

        let empty = WrappedErr { msg: "", src: None };
        let dup = WrappedErr {
            msg: "Name or service not known",
            src: Some(Box::new(empty)),
        };
        let mid = WrappedErr {
            msg: "failed to lookup address information: Name or service not known",
            src: Some(Box::new(dup)),
        };
        let top = WrappedErr {
            msg: "error sending request for url (https://example.invalid/)",
            src: Some(Box::new(mid)),
        };

        assert_eq!(
            format_error_chain(&top),
            "error sending request for url (https://example.invalid/): failed to lookup address information: Name or service not known"
        );
    }
}
