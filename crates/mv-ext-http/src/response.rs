//! Structured HTTP response wrapper with diagnostic JSON decoding.

use bytes::Bytes;
use mv_ext_sdk::{RequestCtx, SdkError, SdkResult, v2};
use reqwest::header::HeaderMap;
use serde::de::DeserializeOwned;
use std::borrow::Cow;
use url::Url;

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl HttpResponse {
    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    #[must_use]
    pub fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    /// Decodes the response body as JSON, returning a `SiteLayoutChanged` diagnostic on failure.
    pub fn json<T: DeserializeOwned>(&self, ctx: &RequestCtx, field: &str) -> SdkResult<T> {
        serde_json::from_slice(&self.body).map_err(|e| {
            let mut builder = ctx
                .error(
                    v2::IssueKind::SiteLayoutChanged,
                    "json_decode_error",
                    format!("Failed to decode JSON for {field}: {e}"),
                )
                .remediation("Upstream API schema may have changed; check upstream diff")
                .upstream_status(i32::from(self.status))
                .context("field", field)
                .context("url_path", crate::path_and_query(self.url.as_str()));
            if let Some(ct) = self.content_type() {
                builder = builder.context("content_type", ct);
            }
            SdkError::from(builder.build())
        })
    }
}
