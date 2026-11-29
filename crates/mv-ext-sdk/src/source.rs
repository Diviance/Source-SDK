//! Author-facing `Source` trait and extension runtime assembly.

use crate::context::RequestCtx;
use crate::error::{SdkError, SdkResult};
use crate::image::ImageBoxStream;
use crate::prefs::secret_keys_of;
use async_trait::async_trait;
use mv_ext_proto::{PROTOCOL_VERSION, v2};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// One scraping source. All RPC methods default to "unsupported" so authors implement only
/// what they declare in `info().capabilities`.
#[async_trait]
pub trait Source: Send + Sync + 'static {
    fn info(&self) -> v2::SourceInfo;

    async fn get_filters(
        &self,
        _ctx: &RequestCtx,
        _req: v2::FiltersRequest,
    ) -> SdkResult<v2::FiltersResponse> {
        Err(SdkError::unimplemented("GetFilters"))
    }

    async fn popular_manga(
        &self,
        _ctx: &RequestCtx,
        _req: v2::ListingRequest,
    ) -> SdkResult<v2::ListingResponse> {
        Err(SdkError::unimplemented("PopularManga"))
    }

    async fn latest_updates(
        &self,
        _ctx: &RequestCtx,
        _req: v2::ListingRequest,
    ) -> SdkResult<v2::ListingResponse> {
        Err(SdkError::unimplemented("LatestUpdates"))
    }

    async fn search_manga(
        &self,
        _ctx: &RequestCtx,
        _req: v2::SearchRequest,
    ) -> SdkResult<v2::ListingResponse> {
        Err(SdkError::unimplemented("SearchManga"))
    }

    async fn manga_update(
        &self,
        _ctx: &RequestCtx,
        _req: v2::MangaUpdateRequest,
    ) -> SdkResult<v2::MangaUpdateResponse> {
        Err(SdkError::unimplemented("MangaUpdate"))
    }

    async fn page_list(
        &self,
        _ctx: &RequestCtx,
        _req: v2::PageListRequest,
    ) -> SdkResult<v2::PageListResponse> {
        Err(SdkError::unimplemented("PageList"))
    }

    async fn resolve_image_url(
        &self,
        _ctx: &RequestCtx,
        _req: v2::ResolveImageUrlRequest,
    ) -> SdkResult<v2::UrlResponse> {
        Err(SdkError::unimplemented("ResolveImageUrl"))
    }

    async fn get_image(
        &self,
        _ctx: &RequestCtx,
        _req: v2::ImageRequest,
    ) -> SdkResult<ImageBoxStream> {
        Err(SdkError::unimplemented("GetImage"))
    }

    async fn resolve_identity(
        &self,
        _ctx: &RequestCtx,
        _req: v2::IdentityCheckRequest,
    ) -> SdkResult<v2::IdentityCheckResponse> {
        Err(SdkError::unimplemented("ResolveIdentity"))
    }

    async fn manga_url(
        &self,
        _ctx: &RequestCtx,
        _req: v2::MangaRefRequest,
    ) -> SdkResult<v2::UrlResponse> {
        Err(SdkError::unimplemented("MangaUrl"))
    }

    async fn chapter_url(
        &self,
        _ctx: &RequestCtx,
        _req: v2::ChapterRefRequest,
    ) -> SdkResult<v2::UrlResponse> {
        Err(SdkError::unimplemented("ChapterUrl"))
    }

    async fn run_diagnostics(
        &self,
        _ctx: &RequestCtx,
        req: v2::DiagnosticsRequest,
    ) -> SdkResult<v2::DiagnosticsReport> {
        Ok(v2::DiagnosticsReport {
            source_id: req.source_id,
            depth: req.depth,
            overall_ok: true,
            checks: vec![v2::DiagnosticCheck {
                name: "worker".to_owned(),
                passed: true,
                summary: "Worker process alive".to_owned(),
                duration_ms: 0,
                error: None,
            }],
        })
    }

    async fn on_shutdown(&self, _req: &v2::ShutdownRequest) {}
}

pub(crate) struct SourceEntry {
    pub source: Arc<dyn Source>,
    pub info: v2::SourceInfo,
    pub secret_keys: HashSet<String>,
}

/// Validated set of sources plus extension metadata; serves as the worker's routing table.
pub struct ExtensionRuntime {
    pub(crate) info: v2::ExtensionInfo,
    pub(crate) order: Vec<String>,
    pub(crate) sources: HashMap<String, SourceEntry>,
}

impl ExtensionRuntime {
    #[must_use]
    pub fn manifest(&self) -> v2::ExtensionManifest {
        v2::ExtensionManifest {
            protocol_version: PROTOCOL_VERSION,
            extension: Some(self.info.clone()),
            sources: self
                .order
                .iter()
                .map(|id| self.sources[id].info.clone())
                .collect(),
        }
    }

    #[must_use]
    pub fn extension_info(&self) -> &v2::ExtensionInfo {
        &self.info
    }
}

pub struct ExtensionBuilder {
    info: v2::ExtensionInfo,
    sources: Vec<Arc<dyn Source>>,
}

impl ExtensionBuilder {
    #[must_use]
    pub fn new(info: v2::ExtensionInfo) -> Self {
        Self {
            info,
            sources: Vec::new(),
        }
    }

    #[must_use]
    pub fn source(mut self, source: impl Source) -> Self {
        self.sources.push(Arc::new(source));
        self
    }

    /// Validates the same invariants the host enforces on `GetManifest`.
    pub fn build(self) -> SdkResult<ExtensionRuntime> {
        if self.info.id.trim().is_empty() {
            return Err(SdkError::InvalidArgument("extension id is empty".into()));
        }
        if self.info.version.trim().is_empty() {
            return Err(SdkError::InvalidArgument(
                "extension version is empty".into(),
            ));
        }
        if self.sources.is_empty() {
            return Err(SdkError::InvalidArgument(
                "extension exposes zero sources".into(),
            ));
        }
        let mut order = Vec::new();
        let mut sources = HashMap::new();
        for source in self.sources {
            let mut info = source.info();
            if info.id.trim().is_empty() {
                return Err(SdkError::InvalidArgument("source id is empty".into()));
            }
            // Password preferences are always secret: enforce so hosts mask/encrypt them.
            for pref in &mut info.preferences {
                if pref.r#type == v2::PreferenceType::Password as i32 {
                    pref.secret = true;
                }
            }
            let secret_keys = secret_keys_of(&info);
            if sources
                .insert(
                    info.id.clone(),
                    SourceEntry {
                        source,
                        info: info.clone(),
                        secret_keys,
                    },
                )
                .is_some()
            {
                return Err(SdkError::InvalidArgument(format!(
                    "duplicate source id '{}'",
                    info.id
                )));
            }
            order.push(info.id);
        }
        Ok(ExtensionRuntime {
            info: self.info,
            order,
            sources,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::pref_password;

    struct S(&'static str, bool);

    #[async_trait]
    impl Source for S {
        fn info(&self) -> v2::SourceInfo {
            let mut pw = pref_password("pw", "pw", "");
            if !self.1 {
                pw.secret = false;
            }
            v2::SourceInfo {
                id: self.0.to_owned(),
                preferences: vec![pw],
                ..Default::default()
            }
        }
    }

    fn info() -> v2::ExtensionInfo {
        v2::ExtensionInfo {
            id: "e".into(),
            version: "1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn validates_ids_and_enforces_password_secret() {
        assert!(ExtensionBuilder::new(info()).build().is_err());
        assert!(
            ExtensionBuilder::new(info())
                .source(S("a", true))
                .source(S("a", true))
                .build()
                .is_err()
        );
        assert!(
            ExtensionBuilder::new(info())
                .source(S("", true))
                .build()
                .is_err()
        );
        let rt = ExtensionBuilder::new(info())
            .source(S("a", false))
            .build()
            .unwrap();
        let m = rt.manifest();
        assert_eq!(m.protocol_version, 2);
        assert!(m.sources[0].preferences[0].secret);
        assert!(rt.sources["a"].secret_keys.contains("pw"));
    }
}
