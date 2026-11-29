//! Scoped element handle (`ElemRef`) with Madara/theme-ready image URL and text extractors.

use crate::document::HtmlDoc;
use crate::text::{best_srcset_url, normalize_whitespace, unescape_html_recursive};
use mv_ext_sdk::SdkResult;
use scraper::{ElementRef, Selector};

const IMAGE_ATTR_PRIORITY: &[&str] = &[
    "data-wpfc-original-src",
    "data-src",
    "data-lazy-src",
    "srcset",
    "data-cfsrc",
    "data-manga-src",
    "data-default-src",
    "data-mature-static",
    "src",
];

#[derive(Clone, Copy)]
pub struct ElemRef<'a> {
    doc: &'a HtmlDoc<'a>,
    inner: ElementRef<'a>,
}

impl std::fmt::Debug for ElemRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElemRef")
            .field("tag", &self.tag_name())
            .finish()
    }
}

impl<'a> ElemRef<'a> {
    #[must_use]
    pub(crate) fn new(doc: &'a HtmlDoc<'a>, inner: ElementRef<'a>) -> Self {
        Self { doc, inner }
    }

    #[must_use]
    pub fn raw(&self) -> ElementRef<'a> {
        self.inner
    }

    #[must_use]
    pub fn tag_name(&self) -> &str {
        self.inner.value().name()
    }

    /// Normalized, entity-unescaped descendant text.
    #[must_use]
    pub fn text(&self) -> String {
        let joined: String = self.inner.text().collect::<Vec<_>>().join(" ");
        normalize_whitespace(&unescape_html_recursive(&joined))
    }

    /// Normalized, entity-unescaped direct text node children only.
    #[must_use]
    pub fn own_text(&self) -> String {
        use scraper::node::Node;
        let mut out = String::new();
        for child in self.inner.children() {
            if let Node::Text(t) = child.value() {
                out.push_str(&t.text);
                out.push(' ');
            }
        }
        normalize_whitespace(&unescape_html_recursive(&out))
    }

    #[must_use]
    pub fn attr(&self, name: &str) -> Option<String> {
        self.inner
            .value()
            .attr(name)
            .map(|v| unescape_html_recursive(v.trim()))
    }

    #[must_use]
    pub fn href(&self) -> Option<String> {
        self.attr("href").filter(|v| !v.is_empty())
    }

    /// Extracts the best image URL using lazy-load attribute priority and skipping `data:` placeholders.
    #[must_use]
    pub fn image_url(&self) -> Option<String> {
        for key in IMAGE_ATTR_PRIORITY {
            let Some(raw) = self.inner.value().attr(key) else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let candidate = if *key == "srcset" {
                best_srcset_url(trimmed)
            } else {
                trimmed.split_whitespace().next().map(str::to_owned)
            };
            if let Some(url) = candidate
                && !url.is_empty()
                && !url.starts_with("data:")
            {
                return Some(unescape_html_recursive(&url));
            }
        }
        None
    }

    #[must_use]
    pub fn has_class(&self, class: &str) -> bool {
        self.inner
            .value()
            .attr("class")
            .is_some_and(|cls| cls.split_whitespace().any(|c| c == class))
    }

    #[must_use]
    pub fn has_ancestor_tag(&self, tag: &str) -> bool {
        let mut cur = self.inner.parent();
        while let Some(node) = cur {
            if let Some(el) = ElementRef::wrap(node)
                && el.value().name().eq_ignore_ascii_case(tag)
            {
                return true;
            }
            cur = node.parent();
        }
        false
    }

    #[must_use]
    pub fn has_ancestor_class(&self, class: &str) -> bool {
        let mut cur = self.inner.parent();
        while let Some(node) = cur {
            if let Some(el) = ElementRef::wrap(node)
                && el
                    .value()
                    .attr("class")
                    .is_some_and(|cls| cls.split_whitespace().any(|c| c == class))
            {
                return true;
            }
            cur = node.parent();
        }
        false
    }

    #[must_use]
    pub fn parent_element(&self) -> Option<ElemRef<'a>> {
        self.inner
            .parent()
            .and_then(ElementRef::wrap)
            .map(|inner| ElemRef::new(self.doc, inner))
    }

    #[must_use]
    pub fn prev_element_sibling(&self) -> Option<ElemRef<'a>> {
        let mut cur = self.inner.prev_sibling();
        while let Some(node) = cur {
            if let Some(el) = ElementRef::wrap(node) {
                return Some(ElemRef::new(self.doc, el));
            }
            cur = node.prev_sibling();
        }
        None
    }

    pub fn select_required(&self, css: &str, field: &str) -> SdkResult<ElemRef<'a>> {
        let sel = self.doc.compile_selector(css)?;
        self.inner
            .select(&sel)
            .next()
            .map(|inner| ElemRef::new(self.doc, inner))
            .ok_or_else(|| {
                self.doc.layout_error(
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
            return Err(self.doc.layout_error(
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
            self.doc.layout_error(
                "attr_miss",
                field,
                css,
                format!("Expected attribute `{attr}` on `{css}` for `{field}` was missing"),
            )
        })
    }

    #[must_use]
    pub fn select_optional(&self, css: &str, field: &str) -> Option<ElemRef<'a>> {
        let found = self.find_optional(css, field);
        if found.is_some() {
            self.doc.ctx().record_optional_field(field);
        }
        found
    }

    fn find_optional(&self, css: &str, field: &str) -> Option<ElemRef<'a>> {
        let Ok(sel) = Selector::parse(css) else {
            return None;
        };
        let found = self
            .inner
            .select(&sel)
            .next()
            .map(|inner| ElemRef::new(self.doc, inner));
        if found.is_none() {
            self.doc.ctx().warn(
                "optional_selector_miss",
                field,
                &format!(
                    "optional selector `{css}` missed on {}",
                    self.doc.url_path()
                ),
            );
        }
        found
    }

    #[must_use]
    pub fn select_text_optional(&self, css: &str, field: &str) -> Option<String> {
        let el = self.find_optional(css, field)?;
        let txt = el.text();
        if txt.is_empty() {
            self.doc.ctx().warn(
                "optional_selector_empty",
                field,
                &format!(
                    "optional selector `{css}` matched empty text on {}",
                    self.doc.url_path()
                ),
            );
            return None;
        }
        self.doc.ctx().record_optional_field(field);
        Some(txt)
    }

    #[must_use]
    pub fn select_attr_optional(&self, css: &str, attr: &str, field: &str) -> Option<String> {
        let el = self.find_optional(css, field)?;
        let value = el.attr(attr).filter(|v| !v.is_empty());
        if value.is_some() {
            self.doc.ctx().record_optional_field(field);
        } else {
            self.doc.ctx().warn(
                "optional_attr_miss",
                field,
                &format!(
                    "optional attribute `{attr}` on `{css}` missed on {}",
                    self.doc.url_path()
                ),
            );
        }
        value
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
            self.doc.ctx().warn(
                "optional_selector_miss",
                field,
                &format!(
                    "optional selector `{css}` matched 0 items on {}",
                    self.doc.url_path()
                ),
            );
        } else {
            self.doc.ctx().record_optional_field(field);
        }
        out
    }

    #[must_use]
    pub fn select_first(&self, css: &str) -> Option<ElemRef<'a>> {
        let sel = Selector::parse(css).ok()?;
        self.inner
            .select(&sel)
            .next()
            .map(|inner| ElemRef::new(self.doc, inner))
    }

    #[must_use]
    pub fn select_all(&self, css: &str) -> Vec<ElemRef<'a>> {
        let Ok(sel) = Selector::parse(css) else {
            return Vec::new();
        };
        self.inner
            .select(&sel)
            .map(|inner| ElemRef::new(self.doc, inner))
            .collect()
    }

    #[must_use]
    pub fn exists(&self, css: &str) -> bool {
        self.select_first(css).is_some()
    }
}
