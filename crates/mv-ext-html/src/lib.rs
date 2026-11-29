//! Diagnostic-aware HTML parsing and selector extraction for MangaVault extensions.

pub mod document;
pub mod element;
pub mod text;

pub use document::{ExtractCtx, HtmlDoc};
pub use element::ElemRef;
pub use text::{
    best_srcset_url, dedup_case_insensitive, normalize_whitespace, strip_html_to_text,
    unescape_html_recursive,
};

#[cfg(test)]
mod tests {
    use super::*;
    use mv_ext_sdk::{
        HostServicesSlot, Preferences, Redactor, RequestCtx, SdkError, SecretString, WorkerEnv, v2,
    };
    use serde::Deserialize;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    fn ctx() -> RequestCtx {
        RequestCtx::new(
            "test-src".to_owned(),
            Arc::new(WorkerEnv::default()),
            Preferences::new(HashMap::new(), HashSet::new()),
            Redactor::new([SecretString::from("supersecret".to_owned())]),
            Arc::new(HostServicesSlot::new(None)),
        )
    }

    #[test]
    fn required_selector_hit_and_miss_produces_redacted_diagnostic() {
        let c = ctx();
        let html = "<html><head><title>Series &amp; Info</title></head><body><h1 class=\"title\">Hello World</h1></body></html>";
        let doc = HtmlDoc::parse(&c, "https://ex.invalid/manga/1?token=secret123", 200, html);

        assert_eq!(
            doc.select_text_required("h1.title", "manga.title").unwrap(),
            "Hello World"
        );

        let err = doc
            .select_text_required("div.missing", "manga.chapters")
            .unwrap_err();
        match err {
            SdkError::Diagnostic(d) => {
                assert_eq!(d.kind, v2::IssueKind::SiteLayoutChanged as i32);
                assert_eq!(d.code, "selector_miss");
                assert_eq!(d.debug_context["field"], "manga.chapters");
                assert_eq!(d.debug_context["selector"], "div.missing");
                assert_eq!(d.debug_context["page_title"], "Series & Info");
                assert_eq!(d.debug_context["http_status"], "200");
                assert!(!d.debug_context["url_path"].contains("secret123"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn optional_selector_miss_records_non_fatal_warning() {
        let c = ctx();
        let doc = HtmlDoc::parse(&c, "https://ex.invalid/series/1", 200, "<html></html>");
        assert_eq!(
            doc.select_text_optional("div.summary__content p", "manga.synopsis"),
            None
        );
        let meta = c.build_response_meta();
        assert_eq!(meta.warnings.len(), 1);
        assert!(meta.present_optional_fields.is_empty());
        assert!(doc.select_optional("html", "page.document").is_some());
        assert_eq!(
            c.build_response_meta().present_optional_fields,
            ["page.document"]
        );
        assert_eq!(meta.warnings[0].code, "optional_selector_miss");
        assert_eq!(meta.warnings[0].field, "manga.synopsis");
    }

    #[test]
    fn invalid_selector_reports_extension_bug() {
        let c = ctx();
        let doc = HtmlDoc::parse(&c, "https://ex.invalid/", 200, "<html></html>");
        let err = doc
            .select_required("div >>> span", "manga.title")
            .unwrap_err();
        assert!(matches!(
            err,
            SdkError::Diagnostic(d)
                if d.kind == v2::IssueKind::ExtensionBug as i32 && d.code == "invalid_css_selector"
        ));
    }

    #[test]
    fn image_url_respects_priority_and_skips_data_uris() {
        let c = ctx();
        let html = r#"
            <img id="a" src="data:image/gif;base64,R0lGOD" data-src="https://cdn.ex/page1.jpg">
            <img id="b" src="https://cdn.ex/low.jpg" srcset="https://cdn.ex/1x.jpg 1x, https://cdn.ex/2x.jpg 2x" data-wpfc-original-src="https://cdn.ex/orig.jpg">
        "#;
        let doc = HtmlDoc::parse(&c, "https://ex.invalid/ch/1", 200, html);
        assert_eq!(
            doc.select_first("#a").unwrap().image_url().as_deref(),
            Some("https://cdn.ex/page1.jpg")
        );
        assert_eq!(
            doc.select_first("#b").unwrap().image_url().as_deref(),
            Some("https://cdn.ex/orig.jpg")
        );
    }

    #[test]
    fn extracts_next_data_json_and_errors_cleanly_when_broken() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct NextPayload {
            props: Props,
        }
        #[derive(Debug, Deserialize, PartialEq)]
        struct Props {
            id: u32,
        }

        let c = ctx();
        let good = r#"<html><script id="__NEXT_DATA__" type="application/json">{"props":{"id":42}}</script></html>"#;
        let doc = HtmlDoc::parse(&c, "https://ex.invalid/", 200, good);
        assert_eq!(doc.next_data::<NextPayload>().unwrap().props.id, 42);

        let bad = r#"<html><script id="__NEXT_DATA__">{not json</script></html>"#;
        let err = HtmlDoc::parse(&c, "https://ex.invalid/", 200, bad)
            .next_data::<NextPayload>()
            .unwrap_err();
        assert!(matches!(
            err,
            SdkError::Diagnostic(d)
                if d.kind == v2::IssueKind::SiteLayoutChanged as i32
                    && d.code == "embedded_json_decode_error"
        ));
    }
}
