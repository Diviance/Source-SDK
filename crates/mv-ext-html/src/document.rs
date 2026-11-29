//! Diagnostic-aware HTML document wrapper (`HtmlDoc` / `ExtractCtx`).

use crate::element::ElemRef;
use crate::text::{normalize_whitespace, unescape_html_recursive};
use mv_ext_sdk::{
    RequestCtx, SdkError, SdkResult,
    redact::{MAX_PAGE_TITLE_CHARS, truncate_chars},
    v2,
};
use scraper::{Html, Selector};
use serde::de::DeserializeOwned;
use url::Url;

/// Diagnostic-aware HTML document wrapper.
///
/// **Async note:** `scraper::Html` is `!Send` (uses `Rc` internally). Parse and extract all
/// fields synchronously inside a helper block or function, and drop `HtmlDoc` before any `.await`.
pub struct HtmlDoc<'a> {
    ctx: &'a RequestCtx,
    url_path: String,
    http_status: u16,
    content_type: String,
    page_title: String,
    doc: Html,
}

pub type ExtractCtx<'a> = HtmlDoc<'a>;

impl<'a> HtmlDoc<'a> {
    #[must_use]
    pub fn parse(ctx: &'a RequestCtx, url: &str, http_status: u16, html: &str) -> Self {
        Self::parse_with_content_type(ctx, url, http_status, "text/html", html)
    }

    #[must_use]
    pub fn parse_with_content_type(
        ctx: &'a RequestCtx,
        url: &str,
        http_status: u16,
        content_type: &str,
        html: &str,
    ) -> Self {
        let doc = Html::parse_document(html);
        let page_title = Selector::parse("title")
            .ok()
            .and_then(|sel| doc.select(&sel).next())
            .map(|el| {
                let raw = el.text().collect::<String>();
                let clean = normalize_whitespace(&unescape_html_recursive(&raw));
                truncate_chars(&clean, MAX_PAGE_TITLE_CHARS)
            })
            .unwrap_or_default();

        Self {
            ctx,
            url_path: redact_url_path(ctx, url),
            http_status,
            content_type: content_type.to_owned(),
            page_title,
            doc,
        }
    }

    #[must_use]
    pub fn ctx(&self) -> &'a RequestCtx {
        self.ctx
    }

    #[must_use]
    pub fn page_title(&self) -> &str {
        &self.page_title
    }

    #[must_use]
    pub fn url_path(&self) -> &str {
        &self.url_path
    }

    #[must_use]
    pub fn http_status(&self) -> u16 {
        self.http_status
    }

    pub(crate) fn compile_selector(&self, css: &str) -> SdkResult<Selector> {
        Selector::parse(css).map_err(|_| {
            SdkError::from(
                self.ctx
                    .error(
                        v2::IssueKind::ExtensionBug,
                        "invalid_css_selector",
                        format!("Extension compiled an invalid CSS selector: `{css}`"),
                    )
                    .remediation("Fix CSS selector syntax in extension source")
                    .context("selector", css)
                    .context("url_path", &self.url_path)
                    .build(),
            )
        })
    }

    /// Builds a `SiteLayoutChanged` diagnostic enriched with redacted URL, HTTP status, `<title>`, and selector.
    #[must_use]
    pub fn layout_error(
        &self,
        code: &str,
        field: &str,
        selector: &str,
        summary: impl Into<String>,
    ) -> SdkError {
        let mut builder = self
            .ctx
            .error(v2::IssueKind::SiteLayoutChanged, code, summary)
            .remediation(
                "Website HTML layout may have changed; check upstream diff or run deep self-test",
            )
            .upstream_status(i32::from(self.http_status))
            .context("field", field)
            .context("selector", selector)
            .context("url_path", &self.url_path)
            .context("http_status", self.http_status.to_string())
            .context("content_type", &self.content_type);
        if !self.page_title.is_empty() {
            builder = builder.context("page_title", &self.page_title);
        }
        SdkError::from(builder.build())
    }

    pub fn select_required(&self, css: &str, field: &str) -> SdkResult<ElemRef<'_>> {
        let sel = self.compile_selector(css)?;
        self.doc
            .select(&sel)
            .next()
            .map(|inner| ElemRef::new(self, inner))
            .ok_or_else(|| {
                self.layout_error(
                    "selector_miss",
                    field,
                    css,
                    format!(
                        "Page layout changed: expected selector `{css}` for `{field}` was not found"
                    ),
                )
            })
    }

    pub fn select_text_required(&self, css: &str, field: &str) -> SdkResult<String> {
        let el = self.select_required(css, field)?;
        let txt = el.text();
        if txt.is_empty() {
            return Err(self.layout_error(
                "empty_required_field",
                field,
                css,
                format!("Selector `{css}` matched empty text for `{field}`"),
            ));
        }
        Ok(txt)
    }

    pub fn select_attr_required(&self, css: &str, attr: &str, field: &str) -> SdkResult<String> {
        let el = self.select_required(css, field)?;
        el.attr(attr).filter(|v| !v.is_empty()).ok_or_else(|| {
            self.layout_error(
                "attr_miss",
                field,
                css,
                format!(
                    "Expected attribute `{attr}` on selector `{css}` for `{field}` was missing"
                ),
            )
        })
    }

    pub fn select_all_required(&self, css: &str, field: &str) -> SdkResult<Vec<ElemRef<'_>>> {
        let sel = self.compile_selector(css)?;
        let matches: Vec<ElemRef<'_>> = self
            .doc
            .select(&sel)
            .map(|inner| ElemRef::new(self, inner))
            .collect();
        if matches.is_empty() {
            return Err(self.layout_error(
                "selector_miss",
                field,
                css,
                format!(
                    "Page layout changed: expected elements `{css}` for `{field}` were not found"
                ),
            ));
        }
        Ok(matches)
    }

    /// Selects an optional element; records a non-fatal `optional_selector_miss` warning if absent.
    #[must_use]
    pub fn select_optional(&self, css: &str, field: &str) -> Option<ElemRef<'_>> {
        let found = self.find_optional(css, field);
        if found.is_some() {
            self.ctx.record_optional_field(field);
        }
        found
    }

    fn find_optional(&self, css: &str, field: &str) -> Option<ElemRef<'_>> {
        let Ok(sel) = Selector::parse(css) else {
            self.ctx.warn(
                "invalid_css_selector",
                field,
                &format!("invalid selector `{css}`"),
            );
            return None;
        };
        let found = self
            .doc
            .select(&sel)
            .next()
            .map(|inner| ElemRef::new(self, inner));
        if found.is_none() {
            self.ctx.warn(
                "optional_selector_miss",
                field,
                &format!("optional selector `{css}` missed on {}", self.url_path),
            );
        }
        found
    }

    #[must_use]
    pub fn select_text_optional(&self, css: &str, field: &str) -> Option<String> {
        let el = self.find_optional(css, field)?;
        let txt = el.text();
        if txt.is_empty() {
            self.ctx.warn(
                "optional_selector_empty",
                field,
                &format!(
                    "optional selector `{css}` matched empty text on {}",
                    self.url_path
                ),
            );
            return None;
        }
        self.ctx.record_optional_field(field);
        Some(txt)
    }

    #[must_use]
    pub fn select_attr_optional(&self, css: &str, attr: &str, field: &str) -> Option<String> {
        let el = self.find_optional(css, field)?;
        let val = el.attr(attr).filter(|v| !v.is_empty());
        if val.is_none() {
            self.ctx.warn(
                "optional_attr_miss",
                field,
                &format!(
                    "optional attribute `{attr}` on `{css}` missed on {}",
                    self.url_path
                ),
            );
        } else {
            self.ctx.record_optional_field(field);
        }
        val
    }

    #[must_use]
    pub fn select_texts_optional(&self, css: &str, field: &str) -> Vec<String> {
        let out: Vec<String> = self
            .select_all(css)
            .into_iter()
            .map(|e| e.text())
            .filter(|t| !t.is_empty())
            .collect();
        if out.is_empty() {
            self.ctx.warn(
                "optional_selector_miss",
                field,
                &format!(
                    "optional selector `{css}` matched 0 items on {}",
                    self.url_path
                ),
            );
        } else {
            self.ctx.record_optional_field(field);
        }
        out
    }

    /// Silent first-match selector (does not record warnings).
    #[must_use]
    pub fn select_first(&self, css: &str) -> Option<ElemRef<'_>> {
        let sel = Selector::parse(css).ok()?;
        self.doc
            .select(&sel)
            .next()
            .map(|inner| ElemRef::new(self, inner))
    }

    /// Silent multi-match selector (does not record warnings).
    #[must_use]
    pub fn select_all(&self, css: &str) -> Vec<ElemRef<'_>> {
        let Ok(sel) = Selector::parse(css) else {
            return Vec::new();
        };
        self.doc
            .select(&sel)
            .map(|inner| ElemRef::new(self, inner))
            .collect()
    }

    #[must_use]
    pub fn exists(&self, css: &str) -> bool {
        self.select_first(css).is_some()
    }

    /// Extracts and deserializes JSON embedded inside a `<script>` tag.
    pub fn script_json_required<T: DeserializeOwned>(
        &self,
        css: &str,
        field: &str,
    ) -> SdkResult<T> {
        let el = self.select_required(css, field)?;
        let raw = el.raw().text().collect::<String>();
        serde_json::from_str(raw.trim()).map_err(|e| {
            self.layout_error(
                "embedded_json_decode_error",
                field,
                css,
                format!("Failed to decode JSON inside `{css}` for `{field}`: {e}"),
            )
        })
    }

    /// Extracts and deserializes Next.js `script#__NEXT_DATA__` payload.
    pub fn next_data<T: DeserializeOwned>(&self) -> SdkResult<T> {
        self.script_json_required("script#__NEXT_DATA__", "next_data")
    }
}

fn redact_url_path(ctx: &RequestCtx, raw: &str) -> String {
    let path_only = if let Ok(u) = Url::parse(raw) {
        match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_owned(),
        }
    } else {
        raw.to_owned()
    };
    ctx.redactor().redact_text(&path_only)
}
