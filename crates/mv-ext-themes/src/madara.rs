//! Shared `Madara` / `MadaraNoAjax` WordPress theme engine.

use crate::chapter::extract_chapter_number;
use crate::date::parse_date;
use crate::filter::{
    FilterValues, filter_checkbox, filter_group, filter_select, filter_sort, filter_text,
};
use mv_ext_html::{ElemRef, HtmlDoc, dedup_case_insensitive, strip_html_to_text};
use mv_ext_http::{HttpConfig, MvHttpClient, path_and_query};
use mv_ext_sdk::{
    ChapterInfoBuilder, ImageBoxStream, MangaDetailsBuilder, RequestCtx, SdkError, SdkResult,
    Source, async_trait, pref_select, v2,
};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use tokio::sync::RwLock;
use url::Url;

static QUALITY_VOLUME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:v[0-9]+-)?(full|high)-quality(?:-|$)").unwrap());
static QUALITY_HEADING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:v[0-9]+\s*-\s*)?(full|high)\s+quality\b").unwrap());
static CHAPTER_SLUG_NUM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^((?:chapter|ch)[-._]*)0*([0-9]+)").unwrap());
static CHAPTER_DUP_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"_[0-9]+$").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChapterMode {
    #[default]
    AjaxWithFallback,
    NewEndpoint,
    NoAjax,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthorMapping {
    #[default]
    Standard,
    AuthorAsCharacters,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum QualityMode {
    #[default]
    None,
    GroupedQualitySections {
        pref_key: String,
    },
}

pub type ExtraParamsHook = Arc<dyn Fn(&RequestCtx, &mut Vec<(String, String)>) + Send + Sync>;

#[derive(Clone)]
pub struct MadaraConfig {
    pub source_id: String,
    pub name: String,
    pub display_name: String,
    pub lang: String,
    pub base_url: String,
    pub is_nsfw: bool,
    pub manga_sub_path: String,
    pub chapter_mode: ChapterMode,
    pub author_mapping: AuthorMapping,
    pub quality_mode: QualityMode,
    pub append_style_list: bool,
    pub wp_cdn_host: Option<String>,
    pub genre_directory: String,
    pub fallback_genres: Vec<(String, String)>,
    pub dynamic_genres: bool,
    pub http: HttpConfig,
    pub extra_preferences: Vec<v2::PreferenceDef>,
    pub extra_listing_params: Option<ExtraParamsHook>,
}

impl MadaraConfig {
    pub fn new(
        source_id: impl Into<String>,
        name: impl Into<String>,
        base_url: &str,
    ) -> SdkResult<Self> {
        let sid = source_id.into();
        let name_str = name.into();
        let http = HttpConfig::new(base_url)?;
        Ok(Self {
            source_id: sid,
            display_name: name_str.clone(),
            name: name_str,
            lang: "en".to_owned(),
            base_url: base_url.trim_end_matches('/').to_owned(),
            is_nsfw: false,
            manga_sub_path: "manga".to_owned(),
            chapter_mode: ChapterMode::AjaxWithFallback,
            author_mapping: AuthorMapping::Standard,
            quality_mode: QualityMode::None,
            append_style_list: false,
            wp_cdn_host: None,
            genre_directory: "manga-genre".to_owned(),
            fallback_genres: Vec::new(),
            dynamic_genres: false,
            http,
            extra_preferences: Vec::new(),
            extra_listing_params: None,
        })
    }
}

pub struct MadaraTheme {
    cfg: MadaraConfig,
    http: MvHttpClient,
    cached_genres: RwLock<Option<Vec<(String, String)>>>,
}

impl MadaraTheme {
    pub fn new(cfg: MadaraConfig) -> SdkResult<Self> {
        Self::with_state_dir(cfg, None)
    }

    pub fn with_state_dir(cfg: MadaraConfig, state_dir: Option<&Path>) -> SdkResult<Self> {
        let http = MvHttpClient::with_state_dir(cfg.http.clone(), state_dir)?;
        Ok(Self {
            cfg,
            http,
            cached_genres: RwLock::new(None),
        })
    }

    fn effective_preferences(&self) -> Vec<v2::PreferenceDef> {
        let mut prefs = self.cfg.extra_preferences.clone();
        if let QualityMode::GroupedQualitySections { pref_key } = &self.cfg.quality_mode
            && !prefs.iter().any(|p| p.key == *pref_key)
        {
            prefs.push(pref_select(
                pref_key,
                "Chapter Image Quality",
                "Select preferred chapter quality section",
                &[
                    ("Full Quality (fallback High)", "full"),
                    ("High Quality Only", "high"),
                    ("All Quality Sections", "all"),
                ],
                "full",
            ));
        }
        prefs
    }

    fn build_filters(&self, genres: &[(String, String)]) -> Vec<v2::FilterDef> {
        let mut defs = vec![
            filter_text("author", "Author"),
            filter_text("artist", "Artist"),
            filter_text("release", "Year of Released"),
            filter_sort(
                "sort",
                "Order By",
                &[
                    ("Relevance", ""),
                    ("Latest", "latest"),
                    ("A-Z", "alphabet"),
                    ("Rating", "rating"),
                    ("Trending", "trending"),
                    ("Most Views", "views"),
                    ("New Manga", "new-manga"),
                ],
                0,
                false,
            ),
            filter_select(
                "adult",
                "Adult Content",
                &[("All", ""), ("None", "0"), ("Only", "1")],
            ),
            filter_select(
                "genre_op",
                "Genre Condition",
                &[("OR (any selected)", ""), ("AND (all selected)", "1")],
            ),
            filter_group(
                "status",
                "Status",
                vec![
                    filter_checkbox("status/on-going", "Ongoing", "on-going"),
                    filter_checkbox("status/end", "Completed", "end"),
                    filter_checkbox("status/canceled", "Cancelled", "canceled"),
                    filter_checkbox("status/on-hold", "On Hold", "on-hold"),
                ],
            ),
        ];

        if !genres.is_empty() {
            let children = genres
                .iter()
                .map(|(label, slug)| filter_checkbox(&format!("genre/{slug}"), label, slug))
                .collect();
            defs.push(filter_group("genres", "Genres", children));
        }
        defs
    }

    fn listing_url(&self, page: i32, order: &str, ctx: &RequestCtx) -> String {
        let page = page.max(1);
        let sub = self.cfg.manga_sub_path.trim_matches('/');
        let base_path = if page > 1 {
            format!("{}/{sub}/page/{page}/", self.cfg.base_url)
        } else {
            format!("{}/{sub}/", self.cfg.base_url)
        };
        let mut pairs = vec![("m_orderby".to_owned(), order.to_owned())];
        if let Some(hook) = &self.cfg.extra_listing_params {
            hook(ctx, &mut pairs);
        }
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in pairs {
            ser.append_pair(&k, &v);
        }
        format!("{base_path}?{}", ser.finish())
    }

    fn search_url(&self, req: &v2::SearchRequest, ctx: &RequestCtx) -> String {
        let page = req.page.max(1);
        let fv = FilterValues::new(&req.filters);
        let mut pairs: Vec<(String, String)> = vec![
            ("s".to_owned(), req.query.trim().to_owned()),
            ("post_type".to_owned(), "wp-manga".to_owned()),
        ];

        if let Some(author) = fv.text("author") {
            pairs.push(("author".to_owned(), author.to_owned()));
        }
        if let Some(artist) = fv.text("artist") {
            pairs.push(("artist".to_owned(), artist.to_owned()));
        }
        if let Some(release) = fv.text("release") {
            pairs.push(("release".to_owned(), release.to_owned()));
        }
        if let Some((idx, _)) = fv.sort("sort") {
            let keys = [
                "",
                "latest",
                "alphabet",
                "rating",
                "trending",
                "views",
                "new-manga",
            ];
            if let Some(val) = keys.get(idx).copied().filter(|s| !s.is_empty()) {
                pairs.push(("m_orderby".to_owned(), val.to_owned()));
            }
        }
        if let Some(adult) = fv.select_value("adult", &[("All", ""), ("None", "0"), ("Only", "1")])
        {
            pairs.push(("adult".to_owned(), adult.to_owned()));
        }
        if let Some(op) = fv.select_value("genre_op", &[("OR", ""), ("AND", "1")]) {
            pairs.push(("op".to_owned(), op.to_owned()));
        }
        for st in fv.group_checked("status/") {
            pairs.push(("status[]".to_owned(), st.to_owned()));
        }
        for slug in fv.group_checked("genre/") {
            pairs.push(("genre[]".to_owned(), slug.to_owned()));
        }
        if let Some(hook) = &self.cfg.extra_listing_params {
            hook(ctx, &mut pairs);
        }

        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in pairs {
            ser.append_pair(&k, &v);
        }
        let path = if page > 1 {
            format!("{}/page/{page}/", self.cfg.base_url)
        } else {
            format!("{}/", self.cfg.base_url)
        };
        format!("{path}?{}", ser.finish())
    }

    fn resolve_target_url(&self, stable_key: &str, canonical_url: &str) -> SdkResult<String> {
        let candidate = if !canonical_url.trim().is_empty() {
            canonical_url
        } else {
            stable_key
        };
        self.http.resolve_url(candidate).ok_or_else(|| {
            SdkError::InvalidArgument(format!("invalid manga/chapter URL '{candidate}'"))
        })
    }

    fn apply_wp_cdn(&self, image_url: &str) -> String {
        let Some(cdn_host) = &self.cfg.wp_cdn_host else {
            return image_url.to_owned();
        };
        let Ok(mut parsed) = Url::parse(image_url) else {
            return image_url.to_owned();
        };
        let Some(orig_host) = parsed.host_str().map(str::to_owned) else {
            return image_url.to_owned();
        };
        if !orig_host.eq_ignore_ascii_case(self.http.base_url().host_str().unwrap_or(""))
            || !parsed.path().starts_with("/wp-content/uploads/")
        {
            return image_url.to_owned();
        }
        let new_path = format!("/{orig_host}{}", parsed.path());
        let _ = parsed.set_scheme("https");
        let _ = parsed.set_port(None);
        if parsed.set_host(Some(cdn_host)).is_ok() {
            parsed.set_path(&new_path);
            parsed.to_string()
        } else {
            image_url.to_owned()
        }
    }

    async fn load_dynamic_genres(&self, ctx: &RequestCtx) -> Vec<(String, String)> {
        if let Some(cached) = self.cached_genres.read().await.clone() {
            return cached;
        }

        let cache_file = ctx
            .env()
            .cache_dir
            .as_ref()
            .map(|d| d.join(format!("{}_genres.json", self.cfg.source_id)));

        let search_url = format!("{}/?s=&post_type=wp-manga", self.cfg.base_url);
        let mut parsed = match self.http.get(ctx, &search_url).await {
            Ok(resp) => parse_genres_html(
                ctx,
                resp.url.as_str(),
                resp.status,
                &resp.text(),
                &self.cfg.genre_directory,
            ),
            Err(err) => {
                ctx.warn(
                    "dynamic_filter_fallback",
                    "filters.genres",
                    &format!("Failed to refresh dynamic genres ({err}); trying listing/fallback"),
                );
                Vec::new()
            }
        };

        if parsed.is_empty() {
            let sub = self.cfg.manga_sub_path.trim_matches('/');
            let dir_url = format!("{}/{sub}/", self.cfg.base_url);
            if let Ok(resp) = self.http.get(ctx, &dir_url).await {
                parsed = parse_genres_html(
                    ctx,
                    resp.url.as_str(),
                    resp.status,
                    &resp.text(),
                    &self.cfg.genre_directory,
                );
            }
        }

        if !parsed.is_empty() {
            if let Some(path) = &cache_file
                && let Some(parent) = path.parent()
            {
                let _ = std::fs::create_dir_all(parent);
                if let Ok(bytes) = serde_json::to_vec(&parsed) {
                    let _ = std::fs::write(path, bytes);
                }
            }
            *self.cached_genres.write().await = Some(parsed.clone());
            return parsed;
        }

        if let Some(path) = &cache_file
            && let Ok(bytes) = std::fs::read(path)
            && let Ok(disk) = serde_json::from_slice::<Vec<(String, String)>>(&bytes)
            && !disk.is_empty()
        {
            *self.cached_genres.write().await = Some(disk.clone());
            return disk;
        }

        self.cfg.fallback_genres.clone()
    }
}

#[async_trait]
impl Source for MadaraTheme {
    fn info(&self) -> v2::SourceInfo {
        let prefs = self.effective_preferences();
        let mut caps = vec![
            v2::Capability::Popular as i32,
            v2::Capability::Latest as i32,
            v2::Capability::Search as i32,
            v2::Capability::MangaUpdate as i32,
            v2::Capability::PageList as i32,
            v2::Capability::ImageStream as i32,
            v2::Capability::StaticFilters as i32,
        ];
        if self.cfg.dynamic_genres {
            caps.push(v2::Capability::DynamicFilters as i32);
        }
        if !prefs.is_empty() {
            caps.push(v2::Capability::Preferences as i32);
        }
        if !self.cfg.http.antibot_enabled {
            caps.push(v2::Capability::DirectImageFetch as i32);
        }

        v2::SourceInfo {
            id: self.cfg.source_id.clone(),
            name: self.cfg.name.clone(),
            display_name: self.cfg.display_name.clone(),
            lang: self.cfg.lang.clone(),
            base_url: self.cfg.base_url.clone(),
            home_url: self.cfg.base_url.clone(),
            version_id: 1,
            supports_latest: true,
            is_configurable: !prefs.is_empty(),
            is_nsfw: self.cfg.is_nsfw,
            capabilities: caps,
            static_filters: self.build_filters(&self.cfg.fallback_genres),
            preferences: prefs,
            filter_schema_revision: "1".to_owned(),
            requires_antibot: self.cfg.http.antibot_enabled,
            requires_browser: false,
            allowed_hosts: self.cfg.http.allowed_antibot_hosts.clone(),
        }
    }

    async fn get_filters(
        &self,
        ctx: &RequestCtx,
        _req: v2::FiltersRequest,
    ) -> SdkResult<v2::FiltersResponse> {
        let genres = if self.cfg.dynamic_genres {
            self.load_dynamic_genres(ctx).await
        } else {
            self.cfg.fallback_genres.clone()
        };
        Ok(v2::FiltersResponse {
            filter_schema_revision: format!("1-{}", genres.len()),
            filters: self.build_filters(&genres),
            ttl_seconds: 3600,
            unchanged: false,
            meta: None,
        })
    }

    async fn popular_manga(
        &self,
        ctx: &RequestCtx,
        req: v2::ListingRequest,
    ) -> SdkResult<v2::ListingResponse> {
        let url = self.listing_url(req.page, "views", ctx);
        let resp = self.http.get(ctx, &url).await?;
        let (mangas, has_next_page) = parse_listing_html(
            ctx,
            &self.http,
            resp.url.as_str(),
            resp.status,
            &resp.text(),
        )?;
        Ok(v2::ListingResponse {
            mangas,
            has_next_page,
            next_cursor: String::new(),
            meta: None,
        })
    }

    async fn latest_updates(
        &self,
        ctx: &RequestCtx,
        req: v2::ListingRequest,
    ) -> SdkResult<v2::ListingResponse> {
        let url = self.listing_url(req.page, "latest", ctx);
        let resp = self.http.get(ctx, &url).await?;
        let (mangas, has_next_page) = parse_listing_html(
            ctx,
            &self.http,
            resp.url.as_str(),
            resp.status,
            &resp.text(),
        )?;
        Ok(v2::ListingResponse {
            mangas,
            has_next_page,
            next_cursor: String::new(),
            meta: None,
        })
    }

    async fn search_manga(
        &self,
        ctx: &RequestCtx,
        req: v2::SearchRequest,
    ) -> SdkResult<v2::ListingResponse> {
        let url = self.search_url(&req, ctx);
        let resp = self.http.get(ctx, &url).await?;
        let (mangas, has_next_page) = parse_listing_html(
            ctx,
            &self.http,
            resp.url.as_str(),
            resp.status,
            &resp.text(),
        )?;
        Ok(v2::ListingResponse {
            mangas,
            has_next_page,
            next_cursor: String::new(),
            meta: None,
        })
    }

    async fn manga_update(
        &self,
        ctx: &RequestCtx,
        req: v2::MangaUpdateRequest,
    ) -> SdkResult<v2::MangaUpdateResponse> {
        let mref = req
            .manga
            .ok_or_else(|| SdkError::InvalidArgument("missing manga ref".into()))?;
        let target_url = self.resolve_target_url(&mref.stable_key, &mref.canonical_url)?;
        let resp = self.http.get(ctx, &target_url).await?;
        let resp_url = resp.url.to_string();
        let status = resp.status;
        let body = resp.text().into_owned();

        let quality_pref = match &self.cfg.quality_mode {
            QualityMode::GroupedQualitySections { pref_key } => ctx
                .prefs()
                .get_string(pref_key)
                .unwrap_or("full")
                .to_owned(),
            QualityMode::None => String::new(),
        };

        let (manga_opt, mut chapters, data_id) = {
            let doc = HtmlDoc::parse(ctx, &resp_url, status, &body);
            let manga = if req.fetch_details {
                Some(parse_details_doc(
                    &doc,
                    &self.http,
                    &resp_url,
                    self.cfg.author_mapping,
                )?)
            } else {
                None
            };
            let chapters = if req.fetch_chapters {
                parse_chapters_doc(
                    &doc,
                    &self.http,
                    self.cfg.append_style_list,
                    &quality_pref,
                    matches!(
                        self.cfg.quality_mode,
                        QualityMode::GroupedQualitySections { .. }
                    ),
                )
            } else {
                Vec::new()
            };
            let data_id = doc
                .select_first("div[id^='manga-chapters-holder']")
                .and_then(|el| el.attr("data-id"))
                .filter(|id| !id.is_empty());
            (manga, chapters, data_id)
        };

        if req.fetch_chapters && chapters.is_empty() && self.cfg.chapter_mode != ChapterMode::NoAjax
        {
            let ajax_headers = [("X-Requested-With", "XMLHttpRequest")];
            let new_ep = format!("{}/ajax/chapters/", target_url.trim_end_matches('/'));
            let ajax_resp = match self.cfg.chapter_mode {
                ChapterMode::NewEndpoint => {
                    self.http.post_form(ctx, &new_ep, &[], &ajax_headers).await
                }
                ChapterMode::AjaxWithFallback => {
                    if let Some(id) = data_id {
                        let admin_ep = format!("{}/wp-admin/admin-ajax.php", self.cfg.base_url);
                        match self
                            .http
                            .post_form(
                                ctx,
                                &admin_ep,
                                &[("action", "manga_get_chapters"), ("manga", id.as_str())],
                                &ajax_headers,
                            )
                            .await
                        {
                            Ok(r) => Ok(r),
                            Err(SdkError::Diagnostic(ref d)) if d.upstream_status == Some(400) => {
                                self.http.post_form(ctx, &new_ep, &[], &ajax_headers).await
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        self.http.post_form(ctx, &new_ep, &[], &ajax_headers).await
                    }
                }
                ChapterMode::NoAjax => unreachable!(),
            }?;

            let ajax_url = ajax_resp.url.to_string();
            let ajax_doc = HtmlDoc::parse(ctx, &ajax_url, ajax_resp.status, &ajax_resp.text());
            chapters = parse_chapters_doc(
                &ajax_doc,
                &self.http,
                self.cfg.append_style_list,
                &quality_pref,
                matches!(
                    self.cfg.quality_mode,
                    QualityMode::GroupedQualitySections { .. }
                ),
            );
        }

        Ok(v2::MangaUpdateResponse {
            manga: manga_opt,
            chapters,
            meta: None,
        })
    }

    async fn page_list(
        &self,
        ctx: &RequestCtx,
        req: v2::PageListRequest,
    ) -> SdkResult<v2::PageListResponse> {
        let cref = req
            .chapter
            .ok_or_else(|| SdkError::InvalidArgument("missing chapter ref".into()))?;
        let target_url = self.resolve_target_url(&cref.stable_key, &cref.canonical_url)?;
        let resp = self.http.get(ctx, &target_url).await?;
        let resp_url = resp.url.to_string();
        let raw_urls = parse_pages_html(ctx, &self.http, &resp_url, resp.status, &resp.text())?;

        let referer = resp_url.clone();
        let pages = raw_urls
            .into_iter()
            .enumerate()
            .map(|(idx, raw)| {
                let image_url = self.apply_wp_cdn(&raw);
                v2::PageInfo {
                    index: i32::try_from(idx).unwrap_or(i32::MAX),
                    page_url: Some(resp_url.clone()),
                    image_url: Some(image_url),
                    fetch_headers: HashMap::from([("Referer".to_owned(), referer.clone())]),
                }
            })
            .collect();

        Ok(v2::PageListResponse { pages, meta: None })
    }

    async fn get_image(
        &self,
        ctx: &RequestCtx,
        req: v2::ImageRequest,
    ) -> SdkResult<ImageBoxStream> {
        let (raw_url, referer) = match req.target {
            Some(v2::image_request::Target::Page(p)) => {
                let url = p.image_url.or(p.page_url).ok_or_else(|| {
                    SdkError::InvalidArgument("image target page has no URL".into())
                })?;
                let ref_hdr = p
                    .fetch_headers
                    .get("Referer")
                    .cloned()
                    .unwrap_or_else(|| format!("{}/", self.cfg.base_url));
                (url, ref_hdr)
            }
            Some(v2::image_request::Target::Cover(c)) => (c.url, format!("{}/", self.cfg.base_url)),
            None => {
                return Err(SdkError::InvalidArgument("missing image target".into()));
            }
        };
        let target = self.apply_wp_cdn(&raw_url);
        self.http
            .fetch_image_stream(ctx, &target, Some(&referer), &[])
            .await
    }

    async fn manga_url(
        &self,
        _ctx: &RequestCtx,
        req: v2::MangaRefRequest,
    ) -> SdkResult<v2::UrlResponse> {
        let m = req
            .manga
            .ok_or_else(|| SdkError::InvalidArgument("missing manga ref".into()))?;
        let url = self.resolve_target_url(&m.stable_key, &m.canonical_url)?;
        Ok(v2::UrlResponse {
            url,
            ..Default::default()
        })
    }

    async fn chapter_url(
        &self,
        _ctx: &RequestCtx,
        req: v2::ChapterRefRequest,
    ) -> SdkResult<v2::UrlResponse> {
        let c = req
            .chapter
            .ok_or_else(|| SdkError::InvalidArgument("missing chapter ref".into()))?;
        let url = self.resolve_target_url(&c.stable_key, &c.canonical_url)?;
        Ok(v2::UrlResponse {
            url,
            ..Default::default()
        })
    }

    async fn run_diagnostics(
        &self,
        ctx: &RequestCtx,
        req: v2::DiagnosticsRequest,
    ) -> SdkResult<v2::DiagnosticsReport> {
        let mut checks = vec![self.http.probe_reachability(ctx, &self.cfg.base_url).await];
        let deep = req.depth == v2::DiagnosticDepth::Deep as i32;
        if deep && checks[0].passed {
            match self
                .popular_manga(
                    ctx,
                    v2::ListingRequest {
                        source_id: req.source_id.clone(),
                        page: 1,
                        ..Default::default()
                    },
                )
                .await
            {
                Ok(listing) if !listing.mangas.is_empty() => {
                    checks.push(v2::DiagnosticCheck {
                        name: "popular_listing".to_owned(),
                        passed: true,
                        summary: format!("Popular listing ({} items)", listing.mangas.len()),
                        duration_ms: 0,
                        error: None,
                    });
                    let target_key = req
                        .canary_key
                        .clone()
                        .unwrap_or_else(|| listing.mangas[0].stable_key.clone());
                    match self
                        .manga_update(
                            ctx,
                            v2::MangaUpdateRequest {
                                source_id: req.source_id.clone(),
                                manga: Some(v2::MangaRef {
                                    stable_key: target_key,
                                    ..Default::default()
                                }),
                                fetch_details: true,
                                fetch_chapters: true,
                                ..Default::default()
                            },
                        )
                        .await
                    {
                        Ok(upd) => {
                            checks.push(v2::DiagnosticCheck {
                                name: "manga_update".to_owned(),
                                passed: !upd.chapters.is_empty(),
                                summary: format!("Loaded {} chapters", upd.chapters.len()),
                                duration_ms: 0,
                                error: None,
                            });
                            if let Some(ch) = upd.chapters.first() {
                                match self
                                    .page_list(
                                        ctx,
                                        v2::PageListRequest {
                                            source_id: req.source_id.clone(),
                                            chapter: Some(v2::ChapterRef {
                                                stable_key: ch.stable_key.clone(),
                                                canonical_url: ch.canonical_url.clone(),
                                                ..Default::default()
                                            }),
                                            ..Default::default()
                                        },
                                    )
                                    .await
                                {
                                    Ok(pl) => checks.push(v2::DiagnosticCheck {
                                        name: "page_list".to_owned(),
                                        passed: !pl.pages.is_empty(),
                                        summary: format!("Resolved {} pages", pl.pages.len()),
                                        duration_ms: 0,
                                        error: None,
                                    }),
                                    Err(err) => checks.push(failed_check("page_list", err)),
                                }
                            }
                        }
                        Err(err) => checks.push(failed_check("manga_update", err)),
                    }
                }
                Ok(_) => checks.push(v2::DiagnosticCheck {
                    name: "popular_listing".to_owned(),
                    passed: false,
                    summary: "Popular listing returned 0 items".to_owned(),
                    duration_ms: 0,
                    error: None,
                }),
                Err(err) => checks.push(failed_check("popular_listing", err)),
            }
        }
        let overall_ok = checks.iter().all(|c| c.passed);
        Ok(v2::DiagnosticsReport {
            source_id: req.source_id,
            depth: req.depth,
            overall_ok,
            checks,
        })
    }
}

fn failed_check(name: &str, err: SdkError) -> v2::DiagnosticCheck {
    let summary = err.to_string();
    let diag = match err {
        SdkError::Diagnostic(d) => Some(*d),
        _ => None,
    };
    v2::DiagnosticCheck {
        name: name.to_owned(),
        passed: false,
        summary,
        duration_ms: 0,
        error: diag,
    }
}

fn parse_genres_html(
    ctx: &RequestCtx,
    url: &str,
    status: u16,
    html: &str,
    genre_directory: &str,
) -> Vec<(String, String)> {
    let doc = HtmlDoc::parse(ctx, url, status, html);
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for input in doc.select_all("input[name='genre[]']") {
        let Some(slug) = input.attr("value").filter(|s| !s.is_empty()) else {
            continue;
        };
        let label = input
            .attr("id")
            .and_then(|id| doc.select_first(&format!("label[for='{id}']")))
            .map(|l| l.text())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| slug.clone());
        if seen.insert(slug.clone()) {
            out.push((label, slug));
        }
    }

    if out.is_empty() {
        let dir = genre_directory.trim_matches('/');
        let selector = if dir.is_empty() || dir == "manga-genre" || dir == "genre" {
            "a[href*='/manga-genre/'], a[href*='/genre/']".to_owned()
        } else {
            format!("a[href*='/{dir}/'], a[href*='/manga-genre/'], a[href*='/genre/']")
        };
        for link in doc.select_all(&selector) {
            let Some(href) = link.href() else {
                continue;
            };
            let slug = href
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned();
            let label = link.text();
            if !slug.is_empty() && !label.is_empty() && seen.insert(slug.clone()) {
                out.push((label, slug));
            }
        }
    }
    out
}

fn parse_listing_html(
    ctx: &RequestCtx,
    http: &MvHttpClient,
    url: &str,
    status: u16,
    html: &str,
) -> SdkResult<(Vec<v2::MangaDetails>, bool)> {
    let doc = HtmlDoc::parse(ctx, url, status, html);
    let items = doc.select_all(".page-item-detail, .manga__item, .c-tabs-item__content");
    let mut result = Vec::new();
    let mut seen = HashSet::new();

    for item in items {
        let link = item
            .select_first(".post-title a, .post-title h3 a, .post-title h5 a")
            .or_else(|| {
                item.select_all("a[href]")
                    .into_iter()
                    .find(|a| !a.has_ancestor_class("item-thumb"))
            });
        let Some(link) = link else {
            continue;
        };
        let Some(raw_href) = link.href() else {
            continue;
        };
        let Some(canonical_url) = http.resolve_url(&raw_href) else {
            continue;
        };
        let stable_key = path_and_query(&canonical_url);
        if stable_key.is_empty() || !seen.insert(stable_key.clone()) {
            continue;
        }

        let img = item.select_first("img");
        let title = {
            let own = link.own_text();
            if !own.is_empty() {
                own
            } else {
                let txt = link.text();
                if !txt.is_empty() {
                    txt
                } else {
                    link.attr("title")
                        .or_else(|| img.and_then(|i| i.attr("alt")))
                        .unwrap_or_default()
                }
            }
        };

        let mut builder = MangaDetailsBuilder::new(stable_key, canonical_url, title);
        if let Some(cover) = img
            .and_then(|i| i.image_url())
            .and_then(|u| http.resolve_url(&u))
        {
            builder = builder.add_cover(cover, Some("front".to_owned()));
        }
        result.push(builder.build());
    }

    let has_next = doc.exists(".wp-pagenavi a.last, a.nextpostslink, a.next")
        || doc.select_all("a.page").into_iter().any(|a| {
            a.prev_element_sibling()
                .is_some_and(|p| p.has_class("current"))
        })
        || doc.select_all("a").into_iter().any(|a| {
            let label = a.text().to_ascii_lowercase();
            matches!(label.as_str(), "next" | "›" | "»")
        });

    Ok((result, has_next))
}

fn is_placeholder_value(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.is_empty() || lower == "-" || lower == "updating" || lower == "atualizando"
}

fn parse_details_doc(
    doc: &HtmlDoc<'_>,
    http: &MvHttpClient,
    canonical_url: &str,
    author_mapping: AuthorMapping,
) -> SdkResult<v2::MangaDetails> {
    let title_sel = ".post-title h1, .post-title h3, #manga-title h1, #manga-title h3";
    let title_el = doc.select_required(title_sel, "manga.title")?;
    let title = {
        let own = title_el.own_text();
        if !own.is_empty() {
            own
        } else {
            let txt = title_el.text();
            if txt.is_empty() {
                return Err(doc.layout_error(
                    "empty_required_field",
                    "manga.title",
                    title_sel,
                    format!("Selector `{title_sel}` matched empty text for `manga.title`"),
                ));
            }
            txt
        }
    };

    let stable_key = path_and_query(canonical_url);
    let mut builder = MangaDetailsBuilder::new(stable_key, canonical_url, title).initialized(true);

    if let Some(cover) = doc
        .select_optional(".summary_image img", "manga.cover")
        .and_then(|img| img.image_url())
        .and_then(|u| http.resolve_url(&u))
    {
        builder = builder.add_cover(cover, Some("front".to_owned()));
    }

    if let Some(desc_el) =
        doc.select_optional(".summary__content, .manga-excerpt", "manga.synopsis")
    {
        let raw_html = desc_el.raw().inner_html();
        let clean = strip_html_to_text(&raw_html);
        if !clean.is_empty() {
            builder = builder.synopsis(clean);
        }
    }

    let authors: Vec<String> = doc
        .select_texts_optional(".author-content a", "manga.authors")
        .into_iter()
        .filter(|a| !is_placeholder_value(a))
        .collect();
    let artists: Vec<String> = doc
        .select_texts_optional(".artist-content a", "manga.artists")
        .into_iter()
        .filter(|a| !is_placeholder_value(a))
        .collect();

    match author_mapping {
        AuthorMapping::Standard => {
            for a in authors {
                builder = builder.add_credit(v2::CreditRole::Author, a);
            }
            for a in artists {
                builder = builder.add_credit(v2::CreditRole::Artist, a);
            }
        }
        AuthorMapping::AuthorAsCharacters => {
            for ch_name in authors {
                builder = builder.add_term(v2::TermNamespace::Character, ch_name);
            }
            for a in artists {
                builder = builder.add_credit(v2::CreditRole::Artist, a);
            }
        }
    }

    for g in dedup_case_insensitive(doc.select_texts_optional(".genres-content a", "manga.genres"))
    {
        builder = builder.add_term(v2::TermNamespace::Genre, g);
    }
    for t in dedup_case_insensitive(
        doc.select_all(".tags-content a")
            .into_iter()
            .map(|e| e.text()),
    ) {
        builder = builder.add_term(v2::TermNamespace::Tag, t);
    }

    for row in doc.select_all(".post-content_item") {
        let heading = row
            .select_first(".summary-heading, h5")
            .map(|h| h.text().to_ascii_lowercase())
            .unwrap_or_default();
        let content = row
            .select_first(".summary-content")
            .map(|c| c.text())
            .unwrap_or_default();
        if content.is_empty() {
            continue;
        }
        if heading.contains("status") {
            builder = builder.status_str(&content);
        } else if heading.contains("alt") {
            for alt in content.split([',', ';', '/']) {
                let t = alt.trim();
                if !is_placeholder_value(t) {
                    builder = builder.add_alt_title("Alternative", None, t);
                }
            }
        } else if heading.contains("type") {
            builder = builder.work_type_str(&content);
        } else if heading.contains("release")
            && let Ok(yr) = content.trim().parse::<i32>()
            && (1900..=2100).contains(&yr)
        {
            builder = builder.release_year(yr);
        }
    }

    if let Some(score_txt) = doc
        .select_first(".post-total-rating .score")
        .map(|e| e.text())
        && let Ok(score) = score_txt.parse::<f64>()
    {
        builder = builder.stats(v2::UpstreamStats {
            rating_score: Some(score),
            rating_scale: Some(5),
            ..Default::default()
        });
    }

    Ok(builder.build())
}

fn parse_chapters_doc(
    doc: &HtmlDoc<'_>,
    http: &MvHttpClient,
    append_style_list: bool,
    quality_pref: &str,
    grouped_quality: bool,
) -> Vec<v2::ChapterInfo> {
    struct Variant {
        chapter: v2::ChapterInfo,
        key: String,
        full_quality: bool,
    }

    let mut variants = Vec::new();
    let mut full_keys = HashSet::new();

    for item in doc.select_all("li.wp-manga-chapter") {
        let Some(link) = item.select_first("a") else {
            continue;
        };
        let Some(raw_href) = link.href() else {
            continue;
        };
        let mut target_url = http.resolve_url(&raw_href).unwrap_or(raw_href);
        if append_style_list {
            target_url = with_style_list(&target_url);
        }
        let stable_key = path_and_query(&target_url);
        let name = link.text();

        let (key, mut is_full) = chapter_quality_from_url(&target_url);
        if grouped_quality && let Some(sec) = chapter_section_quality(&item) {
            is_full = sec == "full";
        }

        let mut builder = ChapterInfoBuilder::new(stable_key, target_url.clone(), name.clone());
        if let Some(num) = extract_chapter_number(&name, Some(&target_url)) {
            builder = builder.chapter_number(&num);
        }
        if let Some(ts) = parse_madara_chapter_date(&item) {
            doc.ctx().record_optional_field("chapter.published_at");
            builder = builder.published_at_ms(ts);
        } else {
            doc.ctx().warn(
                "optional_selector_miss",
                "chapter.published_at",
                "No chapter date could be extracted",
            );
        }
        if grouped_quality {
            builder = builder.quality_label(if is_full { "Full" } else { "High" });
        }

        if is_full {
            full_keys.insert(key.clone());
        }
        variants.push(Variant {
            chapter: builder.build(),
            key,
            full_quality: is_full,
        });
    }

    if !grouped_quality {
        return variants.into_iter().map(|v| v.chapter).collect();
    }

    variants
        .into_iter()
        .filter(|v| {
            if quality_pref == "high" && v.full_quality {
                return false;
            }
            if quality_pref != "all"
                && quality_pref != "high"
                && !v.full_quality
                && full_keys.contains(&v.key)
            {
                return false;
            }
            true
        })
        .map(|v| v.chapter)
        .collect()
}

fn with_style_list(raw: &str) -> String {
    let base = raw.split("?style=paged").next().unwrap_or(raw);
    if base.contains("style=list") {
        base.to_owned()
    } else if base.contains('?') {
        format!("{base}&style=list")
    } else {
        format!("{base}?style=list")
    }
}

fn chapter_section_quality(item: &ElemRef<'_>) -> Option<&'static str> {
    let mut cur = item.parent_element();
    while let Some(parent) = cur {
        if parent.tag_name() == "li" && parent.has_class("has-child") {
            for child in parent.select_all(":scope > a.has-child") {
                if let Some(caps) = QUALITY_HEADING_RE.captures(&child.text()) {
                    return Some(if caps[1].eq_ignore_ascii_case("full") {
                        "full"
                    } else {
                        "high"
                    });
                }
            }
        }
        cur = parent.parent_element();
    }
    None
}

fn chapter_quality_from_url(raw_url: &str) -> (String, bool) {
    let Ok(parsed) = Url::parse(raw_url) else {
        return (raw_url.to_owned(), false);
    };
    let mut parts: Vec<String> = parsed
        .path()
        .trim_matches('/')
        .split('/')
        .map(str::to_owned)
        .collect();
    let mut is_full = false;
    if parts.len() > 3 {
        let mut remove_idx = None;
        for (idx, seg) in parts.iter().enumerate().take(parts.len() - 1).skip(2) {
            if let Some(caps) = QUALITY_VOLUME_RE.captures(seg) {
                is_full = caps[1].eq_ignore_ascii_case("full");
                remove_idx = Some(idx);
                break;
            }
        }
        if let Some(idx) = remove_idx {
            parts.remove(idx);
        }
    }
    if let Some(last) = parts.last_mut()
        && CHAPTER_SLUG_NUM_RE.is_match(last)
    {
        let stripped = CHAPTER_DUP_SUFFIX_RE.replace(last, "").into_owned();
        *last = CHAPTER_SLUG_NUM_RE.replace(&stripped, "$1$2").into_owned();
    }
    (parts.join("/"), is_full)
}

fn parse_madara_chapter_date(item: &ElemRef<'_>) -> Option<i64> {
    let mut candidates = Vec::new();
    for img in item.select_all("img") {
        if !img.has_class("thumb")
            && let Some(alt) = img.attr("alt")
        {
            candidates.push(alt);
        }
    }
    for a in item.select_all("span a[title]") {
        if let Some(t) = a.attr("title") {
            candidates.push(t);
        }
    }
    for el in item.select_all(".timediff, .chapter-release-date") {
        if !el.has_class("views") {
            candidates.push(el.text());
        }
    }
    for cand in candidates {
        if let Some(ts) = parse_date(&cand) {
            return Some(ts);
        }
    }
    None
}

fn parse_pages_html(
    ctx: &RequestCtx,
    http: &MvHttpClient,
    url: &str,
    status: u16,
    html: &str,
) -> SdkResult<Vec<String>> {
    let doc = HtmlDoc::parse(ctx, url, status, html);
    let mut urls = collect_page_urls(&doc, http, ".page-break img, .blocks-gallery-item img");
    if urls.is_empty() {
        urls = collect_page_urls(&doc, http, ".reading-content img");
    }
    let deduped = dedup_case_insensitive(urls);
    if deduped.is_empty() {
        return Err(doc.layout_error(
            "empty_pages",
            "chapter.pages",
            ".page-break img, .blocks-gallery-item img, .reading-content img",
            "No chapter page images found",
        ));
    }
    Ok(deduped)
}

fn collect_page_urls(doc: &HtmlDoc<'_>, http: &MvHttpClient, selector: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for img in doc.select_all(selector) {
        if img.attr("id").as_deref() == Some("image-99999") || img.has_ancestor_tag("noscript") {
            continue;
        }
        if let Some(raw) = img.image_url()
            && let Some(resolved) = http.resolve_url(&raw)
        {
            urls.push(resolved);
        }
    }
    urls
}
