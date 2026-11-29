//! Shared `MangaK` / MangaBuddy theme engine (Next.js `__NEXT_DATA__` + JSON API).

use crate::chapter::extract_chapter_number;
use crate::date::parse_date;
use crate::filter::{
    FilterValues, filter_group, filter_select, filter_sort, filter_text, filter_tristate,
};
use mv_ext_html::{HtmlDoc, strip_html_to_text};
use mv_ext_http::{HttpConfig, MvHttpClient, path_and_query};
use mv_ext_sdk::{
    ChapterInfoBuilder, ImageBoxStream, MangaDetailsBuilder, RequestCtx, SdkError, SdkResult,
    Source, async_trait, normalize_decimal_str, pref_multi_select, v2,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::RwLock;
use url::Url;

#[derive(Clone)]
pub struct MangaKConfig {
    pub source_id: String,
    pub name: String,
    pub display_name: String,
    pub lang: String,
    pub base_url: String,
    pub api_url: String,
    pub is_nsfw: bool,
    pub fallback_cdn_pattern: Option<String>,
    pub fallback_cdn_host: Option<String>,
    pub default_blacklist: Vec<String>,
    pub http: HttpConfig,
}

impl MangaKConfig {
    pub fn new(
        source_id: impl Into<String>,
        name: impl Into<String>,
        base_url: &str,
        api_url: &str,
    ) -> SdkResult<Self> {
        let mut http = HttpConfig::new(base_url)?;
        let mut hosts = Vec::new();
        if let Ok(u) = Url::parse(base_url)
            && let Some(h) = u.host_str()
        {
            hosts.push(h.to_owned());
        }
        if let Ok(u) = Url::parse(api_url)
            && let Some(h) = u.host_str()
        {
            hosts.push(h.to_owned());
        }
        http = http.allowed_antibot_hosts(hosts);

        let name_str = name.into();
        Ok(Self {
            source_id: source_id.into(),
            display_name: name_str.clone(),
            name: name_str,
            lang: "en".to_owned(),
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_url: api_url.trim_end_matches('/').to_owned(),
            is_nsfw: false,
            fallback_cdn_pattern: None,
            fallback_cdn_host: None,
            default_blacklist: Vec::new(),
            http,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EntityDto {
    #[serde(default)]
    name: String,
    #[serde(default)]
    slug: String,
}

#[derive(Debug, Clone, Deserialize)]
struct SearchResponseDto {
    data: SearchDataDto,
}

#[derive(Debug, Clone, Deserialize)]
struct SearchDataDto {
    #[serde(default)]
    items: Vec<MangaDto>,
    #[serde(default)]
    pagination: PaginationDto,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct PaginationDto {
    #[serde(default)]
    has_next: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct MangaDto {
    #[serde(default)]
    id: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    cover: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    status: String,
    #[serde(default, rename = "type")]
    work_type: Option<EntityDto>,
    #[serde(default)]
    authors: Vec<EntityDto>,
    #[serde(default)]
    artists: Vec<EntityDto>,
    #[serde(default)]
    demographics: Vec<EntityDto>,
    #[serde(default)]
    formats: Vec<EntityDto>,
    #[serde(default)]
    genres: Vec<EntityDto>,
    #[serde(default)]
    tags: Vec<EntityDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct NextRootDto {
    props: NextPropsDto,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NextPropsDto {
    page_props: NextPagePropsDto,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NextPagePropsDto {
    initial_manga: Option<MangaDto>,
    initial_chapter: Option<NextChapterDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct NextChapterDto {
    #[serde(default)]
    images: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ChaptersResponseDto {
    data: ChaptersDataDto,
}

#[derive(Debug, Clone, Deserialize)]
struct ChaptersDataDto {
    #[serde(default)]
    chapters: Vec<ChapterDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct ChapterDto {
    #[serde(default)]
    url: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    chapter_number: Option<serde_json::Value>,
    #[serde(default)]
    number: Option<serde_json::Value>,
    #[serde(default)]
    scanlator: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GenresResponseDto {
    data: GenresDataDto,
}

#[derive(Debug, Clone, Deserialize)]
struct GenresDataDto {
    #[serde(default)]
    items: Vec<EntityDto>,
}

pub struct MangaKTheme {
    cfg: MangaKConfig,
    http: MvHttpClient,
    fallback_regex: Option<Regex>,
    genres: RwLock<Option<Vec<EntityDto>>>,
}

impl MangaKTheme {
    pub fn new(cfg: MangaKConfig) -> SdkResult<Self> {
        Self::with_state_dir(cfg, None)
    }

    pub fn with_state_dir(cfg: MangaKConfig, state_dir: Option<&Path>) -> SdkResult<Self> {
        let fallback_regex = cfg
            .fallback_cdn_pattern
            .as_deref()
            .map(Regex::new)
            .transpose()
            .map_err(|e| SdkError::InvalidArgument(format!("invalid fallback_cdn_pattern: {e}")))?;
        let http = MvHttpClient::with_state_dir(cfg.http.clone(), state_dir)?;
        Ok(Self {
            cfg,
            http,
            fallback_regex,
            genres: RwLock::new(None),
        })
    }

    async fn load_genres(&self, ctx: &RequestCtx) -> SdkResult<Vec<EntityDto>> {
        if let Some(cached) = self.genres.read().await.clone() {
            return Ok(cached);
        }

        let cache_file = ctx
            .env()
            .cache_dir
            .as_ref()
            .or(ctx.env().state_dir.as_ref())
            .map(|d| d.join("genres.json"));

        let url = format!("{}/genres", self.cfg.api_url);
        match self
            .http
            .get_json::<GenresResponseDto>(ctx, &url, "filters.genres")
            .await
        {
            Ok(resp) if !resp.data.items.is_empty() => {
                let mut items = resp.data.items;
                items.sort_by(|a, b| a.slug.cmp(&b.slug));
                if let Some(path) = &cache_file
                    && let Some(parent) = path.parent()
                {
                    let _ = std::fs::create_dir_all(parent);
                    if let Ok(bytes) = serde_json::to_vec(&items) {
                        let _ = std::fs::write(path, bytes);
                    }
                }
                *self.genres.write().await = Some(items.clone());
                Ok(items)
            }
            Ok(_) | Err(_) => {
                if let Some(path) = &cache_file
                    && let Ok(bytes) = std::fs::read(path)
                    && let Ok(items) = serde_json::from_slice::<Vec<EntityDto>>(&bytes)
                    && !items.is_empty()
                {
                    ctx.warn(
                        "genres_cache_fallback",
                        "filters.genres",
                        "Served cached genres list after API error",
                    );
                    *self.genres.write().await = Some(items.clone());
                    return Ok(items);
                }
                Ok(Vec::new())
            }
        }
    }

    fn build_filters(&self, genres: &[EntityDto]) -> Vec<v2::FilterDef> {
        let mut defs = vec![
            filter_sort(
                "sort",
                "Sort",
                &[
                    ("Latest", "latest"),
                    ("Popular (Week)", "popular"),
                    ("Rating", "rating"),
                    ("A-Z", "az"),
                ],
                0,
                false,
            ),
            filter_select(
                "content_rating",
                "Content Rating",
                &[
                    ("All", ""),
                    ("Safe", "safe"),
                    ("Suggestive", "suggestive"),
                    ("Erotica", "erotica"),
                ],
            ),
            filter_select(
                "status",
                "Status",
                &[
                    ("All", ""),
                    ("Ongoing", "ongoing"),
                    ("Completed", "completed"),
                    ("Hiatus", "hiatus"),
                    ("Cancelled", "cancelled"),
                ],
            ),
            filter_select(
                "type",
                "Type",
                &[
                    ("All", ""),
                    ("Manga", "manga"),
                    ("Manhwa", "manhwa"),
                    ("Manhua", "manhua"),
                ],
            ),
            filter_text("author", "Author"),
            filter_text("tag", "Tag"),
            filter_text("min_ch", "Min Chapters"),
            filter_text("max_ch", "Max Chapters"),
        ];
        if !genres.is_empty() {
            let children = genres
                .iter()
                .map(|g| filter_tristate(&format!("genres/{}", g.slug), &g.name, &g.slug))
                .collect();
            defs.push(filter_group("genres", "Genres", children));
        }
        defs
    }

    async fn list_titles(
        &self,
        ctx: &RequestCtx,
        kind: &str,
        page: i32,
        query: &str,
        filters: &[v2::FilterChange],
    ) -> SdkResult<v2::ListingResponse> {
        let page = page.max(1);
        let mut pairs = vec![
            ("page".to_owned(), page.to_string()),
            ("limit".to_owned(), "24".to_owned()),
        ];

        let fv = FilterValues::new(filters);
        let mut blocked: HashSet<String> =
            if let Some(multi) = ctx.prefs().get_multi("pref_blacklist") {
                multi.iter().cloned().collect()
            } else {
                self.cfg.default_blacklist.iter().cloned().collect()
            };
        let mut included = Vec::new();

        match kind {
            "popular" => {
                pairs.push(("sort".to_owned(), "popular".to_owned()));
                pairs.push(("window".to_owned(), "week".to_owned()));
            }
            "latest" => {
                pairs.push(("sort".to_owned(), "latest".to_owned()));
            }
            _ => {
                let clean: String = query
                    .chars()
                    .filter(|c| c.is_alphanumeric() || *c == ' ')
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let clipped: String = clean.chars().take(50).collect();
                if !clipped.is_empty() {
                    pairs.push(("q".to_owned(), clipped));
                }
                if let Some((idx, _)) = fv.sort("sort") {
                    let keys = ["latest", "popular", "rating", "az"];
                    if let Some(s) = keys.get(idx) {
                        pairs.push(("sort".to_owned(), (*s).to_owned()));
                    }
                }
                for (id, opts) in [
                    (
                        "content_rating",
                        &[
                            ("All", ""),
                            ("Safe", "safe"),
                            ("Suggestive", "suggestive"),
                            ("Erotica", "erotica"),
                        ][..],
                    ),
                    (
                        "status",
                        &[
                            ("All", ""),
                            ("Ongoing", "ongoing"),
                            ("Completed", "completed"),
                            ("Hiatus", "hiatus"),
                            ("Cancelled", "cancelled"),
                        ][..],
                    ),
                    (
                        "type",
                        &[
                            ("All", ""),
                            ("Manga", "manga"),
                            ("Manhwa", "manhwa"),
                            ("Manhua", "manhua"),
                        ][..],
                    ),
                ] {
                    if let Some(val) = fv.select_value(id, opts) {
                        pairs.push((id.to_owned(), val.to_owned()));
                    }
                }
                for key in ["author", "min_ch", "max_ch"] {
                    if let Some(val) = fv.text(key) {
                        pairs.push((key.to_owned(), val.to_owned()));
                    }
                }
                if let Some(tag) = fv.text("tag") {
                    pairs.push(("tag".to_owned(), tag_slug(tag)));
                }
                for inc in fv.group_included("genres/") {
                    blocked.remove(inc);
                    included.push(inc.to_owned());
                }
                for exc in fv.group_excluded("genres/") {
                    blocked.insert(exc.to_owned());
                }
            }
        }

        included.sort();
        let mut excluded: Vec<String> = blocked.into_iter().collect();
        excluded.sort();
        if !included.is_empty() {
            pairs.push(("genres".to_owned(), included.join(",")));
        }
        if !excluded.is_empty() {
            pairs.push(("exclude".to_owned(), excluded.join(",")));
        }

        let query_str = {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in pairs {
                ser.append_pair(&k, &v);
            }
            ser.finish()
        };
        let url = format!("{}/titles/search?{query_str}", self.cfg.api_url);
        let resp: SearchResponseDto = self.http.get_json(ctx, &url, "listing.items").await?;

        let mangas = resp
            .data
            .items
            .into_iter()
            .map(|dto| self.dto_to_manga(dto, false))
            .collect();

        Ok(v2::ListingResponse {
            mangas,
            has_next_page: resp.data.pagination.has_next,
            next_cursor: String::new(),
            meta: None,
        })
    }

    fn dto_to_manga(&self, dto: MangaDto, initialized: bool) -> v2::MangaDetails {
        let canonical_url = self
            .http
            .resolve_url(&dto.url)
            .unwrap_or_else(|| format!("{}{}", self.cfg.base_url, dto.url));
        let stable_key = path_and_query(&canonical_url);
        let mut b = MangaDetailsBuilder::new(stable_key, canonical_url, dto.name)
            .upstream_id(dto.id)
            .status_str(&dto.status)
            .initialized(initialized);

        let synopsis = strip_html_to_text(&dto.summary);
        if !synopsis.is_empty() {
            b = b.synopsis(synopsis);
        }
        if !dto.cover.is_empty()
            && let Some(cover_url) = self.http.resolve_url(&dto.cover)
        {
            b = b.add_cover(cover_url, Some("front".to_owned()));
        }
        if let Some(wt) = &dto.work_type {
            b = b.work_type_str(&wt.name);
        }
        for a in dto.authors {
            b = b.add_credit(v2::CreditRole::Author, a.name);
        }
        for a in dto.artists {
            b = b.add_credit(v2::CreditRole::Artist, a.name);
        }
        for d in dto.demographics {
            b = b.add_term(v2::TermNamespace::Demographic, d.name);
        }
        for f in dto.formats {
            b = b.add_term(v2::TermNamespace::Theme, f.name);
        }
        for g in dto.genres {
            b = b.add_term(v2::TermNamespace::Genre, g.name);
        }
        for t in dto.tags {
            b = b.add_term(v2::TermNamespace::Tag, t.name);
        }
        b.build()
    }
}

#[async_trait]
impl Source for MangaKTheme {
    fn info(&self) -> v2::SourceInfo {
        let prefs = vec![pref_multi_select(
            "pref_blacklist",
            "Blocked Genres",
            "Genres excluded by default from listings and searches",
            &[],
        )];
        v2::SourceInfo {
            id: self.cfg.source_id.clone(),
            name: self.cfg.name.clone(),
            display_name: self.cfg.display_name.clone(),
            lang: self.cfg.lang.clone(),
            base_url: self.cfg.base_url.clone(),
            home_url: self.cfg.base_url.clone(),
            version_id: 1,
            supports_latest: true,
            is_configurable: true,
            is_nsfw: self.cfg.is_nsfw,
            capabilities: vec![
                v2::Capability::Popular as i32,
                v2::Capability::Latest as i32,
                v2::Capability::Search as i32,
                v2::Capability::MangaUpdate as i32,
                v2::Capability::PageList as i32,
                v2::Capability::ImageStream as i32,
                v2::Capability::DynamicFilters as i32,
                v2::Capability::Preferences as i32,
            ],
            static_filters: self.build_filters(&[]),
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
        let genres = self.load_genres(ctx).await?;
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
        self.list_titles(ctx, "popular", req.page, "", &[]).await
    }

    async fn latest_updates(
        &self,
        ctx: &RequestCtx,
        req: v2::ListingRequest,
    ) -> SdkResult<v2::ListingResponse> {
        self.list_titles(ctx, "latest", req.page, "", &[]).await
    }

    async fn search_manga(
        &self,
        ctx: &RequestCtx,
        req: v2::SearchRequest,
    ) -> SdkResult<v2::ListingResponse> {
        self.list_titles(ctx, "search", req.page, &req.query, &req.filters)
            .await
    }

    async fn manga_update(
        &self,
        ctx: &RequestCtx,
        req: v2::MangaUpdateRequest,
    ) -> SdkResult<v2::MangaUpdateResponse> {
        let mref = req
            .manga
            .ok_or_else(|| SdkError::InvalidArgument("missing manga ref".into()))?;
        let target_url = self
            .http
            .resolve_url(if !mref.canonical_url.is_empty() {
                &mref.canonical_url
            } else {
                &mref.stable_key
            })
            .ok_or_else(|| SdkError::InvalidArgument("invalid manga ref URL".into()))?;

        let mut title_id = mref.upstream_id.clone().unwrap_or_default();
        if title_id.is_empty()
            && !mref.provider_payload.is_empty()
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&mref.provider_payload)
            && let Some(id) = v.get("id").and_then(|x| x.as_str())
        {
            title_id = id.to_owned();
        }

        let mut manga_out = None;
        if req.fetch_details || (req.fetch_chapters && title_id.is_empty()) {
            let resp = self.http.get(ctx, &target_url).await?;
            let resp_url = resp.url.to_string();
            let status = resp.status;
            let body = resp.text().into_owned();
            let next: NextRootDto = {
                let doc = HtmlDoc::parse(ctx, &resp_url, status, &body);
                doc.next_data()?
            };
            let dto = next.props.page_props.initial_manga.ok_or_else(|| {
                SdkError::from(
                    ctx.error(
                        v2::IssueKind::SiteLayoutChanged,
                        "missing_initial_manga",
                        "__NEXT_DATA__ missing props.pageProps.initialManga",
                    )
                    .context("url_path", path_and_query(&resp_url))
                    .build(),
                )
            })?;
            title_id.clone_from(&dto.id);
            if req.fetch_details {
                let mut built = self.dto_to_manga(dto, true);
                built.provider_payload =
                    serde_json::to_vec(&serde_json::json!({ "id": title_id })).unwrap_or_default();
                manga_out = Some(built);
            }
        }

        let mut chapters_out = Vec::new();
        if req.fetch_chapters {
            if title_id.is_empty() {
                return Err(SdkError::InvalidArgument(
                    "missing upstream title id for MangaK chapters".into(),
                ));
            }
            let cv = chrono::Utc::now().timestamp_millis();
            let chapters_url = format!("{}/titles/{title_id}/chapters?cv={cv}", self.cfg.api_url);
            let ch_resp: ChaptersResponseDto = self
                .http
                .get_json(ctx, &chapters_url, "manga.chapters")
                .await?;

            let mut sortable: Vec<(f64, v2::ChapterInfo)> = ch_resp
                .data
                .chapters
                .into_iter()
                .map(|ch| {
                    let canonical = self
                        .http
                        .resolve_url(&ch.url)
                        .unwrap_or_else(|| format!("{}{}", self.cfg.base_url, ch.url));
                    let stable_key = path_and_query(&canonical);
                    let num_str = json_num_str(ch.chapter_number.as_ref())
                        .or_else(|| extract_chapter_number(&ch.name, Some(&canonical)))
                        .or_else(|| json_num_str(ch.number.as_ref()));
                    let sort_key = num_str
                        .as_deref()
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(-1.0);

                    let mut b = ChapterInfoBuilder::new(stable_key, canonical, ch.name);
                    if let Some(n) = num_str.as_deref() {
                        b = b.chapter_number(n);
                    }
                    if let Some(ts) = parse_date(&ch.updated_at) {
                        b = b.published_at_ms(ts);
                    }
                    if let Some(sc) = ch.scanlator {
                        b = b.add_scanlator(sc);
                    }
                    (sort_key, b.build())
                })
                .collect();

            sortable.sort_by(|a, b| b.0.total_cmp(&a.0));
            chapters_out = sortable.into_iter().map(|(_, c)| c).collect();
        }

        Ok(v2::MangaUpdateResponse {
            manga: manga_out,
            chapters: chapters_out,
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
        let target_url = self
            .http
            .resolve_url(if !cref.canonical_url.is_empty() {
                &cref.canonical_url
            } else {
                &cref.stable_key
            })
            .ok_or_else(|| SdkError::InvalidArgument("invalid chapter ref URL".into()))?;

        let resp = self.http.get(ctx, &target_url).await?;
        let resp_url = resp.url.to_string();
        let status = resp.status;
        let body = resp.text().into_owned();
        let next: NextRootDto = {
            let doc = HtmlDoc::parse(ctx, &resp_url, status, &body);
            doc.next_data()?
        };

        let images = next
            .props
            .page_props
            .initial_chapter
            .map(|c| c.images)
            .unwrap_or_default();
        if images.is_empty() {
            return Err(SdkError::from(
                ctx.error(
                    v2::IssueKind::SiteLayoutChanged,
                    "empty_pages",
                    "__NEXT_DATA__ missing initialChapter.images",
                )
                .context("url_path", path_and_query(&resp_url))
                .build(),
            ));
        }

        let headers = HashMap::from([
            ("Referer".to_owned(), format!("{}/", self.cfg.base_url)),
            ("Origin".to_owned(), self.cfg.base_url.clone()),
        ]);

        let pages = images
            .into_iter()
            .filter_map(|raw| self.http.resolve_url(&raw))
            .enumerate()
            .map(|(idx, img_url)| v2::PageInfo {
                index: i32::try_from(idx).unwrap_or(i32::MAX),
                page_url: Some(resp_url.clone()),
                image_url: Some(img_url),
                fetch_headers: headers.clone(),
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
                let u = p.image_url.or(p.page_url).ok_or_else(|| {
                    SdkError::InvalidArgument("image page target has no URL".into())
                })?;
                let r = p
                    .fetch_headers
                    .get("Referer")
                    .cloned()
                    .unwrap_or_else(|| format!("{}/", self.cfg.base_url));
                (u, r)
            }
            Some(v2::image_request::Target::Cover(c)) => (c.url, format!("{}/", self.cfg.base_url)),
            None => return Err(SdkError::InvalidArgument("missing image target".into())),
        };

        let extra = [("Origin", self.cfg.base_url.as_str())];
        match self
            .http
            .fetch_image_stream(ctx, &raw_url, Some(&referer), &extra)
            .await
        {
            Ok(stream) => Ok(stream),
            Err(primary_err) => {
                if let (Some(re), Some(fb_host)) =
                    (&self.fallback_regex, &self.cfg.fallback_cdn_host)
                    && let Ok(mut parsed) = Url::parse(&raw_url)
                    && let Some(host) = parsed.host_str()
                    && re.is_match(host)
                    && parsed.set_host(Some(fb_host)).is_ok()
                {
                    ctx.warn(
                        "fallback_cdn_used",
                        "chapter.image",
                        &format!("Primary CDN failed ({primary_err}); retrying on {fb_host}"),
                    );
                    return self
                        .http
                        .fetch_image_stream(ctx, parsed.as_str(), Some(&referer), &extra)
                        .await;
                }
                Err(primary_err)
            }
        }
    }

    async fn manga_url(
        &self,
        _ctx: &RequestCtx,
        req: v2::MangaRefRequest,
    ) -> SdkResult<v2::UrlResponse> {
        let m = req
            .manga
            .ok_or_else(|| SdkError::InvalidArgument("missing manga ref".into()))?;
        let url = self
            .http
            .resolve_url(if !m.canonical_url.is_empty() {
                &m.canonical_url
            } else {
                &m.stable_key
            })
            .ok_or_else(|| SdkError::InvalidArgument("invalid manga URL".into()))?;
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
        let url = self
            .http
            .resolve_url(if !c.canonical_url.is_empty() {
                &c.canonical_url
            } else {
                &c.stable_key
            })
            .ok_or_else(|| SdkError::InvalidArgument("invalid chapter URL".into()))?;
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
        let mut checks = vec![
            self.http.probe_reachability(ctx, &self.cfg.base_url).await,
            self.http
                .probe_reachability(ctx, &format!("{}/genres", self.cfg.api_url))
                .await,
        ];
        if req.depth == v2::DiagnosticDepth::Deep as i32 && checks.iter().all(|c| c.passed) {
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
                    let first = &listing.mangas[0];
                    let target = v2::MangaRef {
                        stable_key: req
                            .canary_key
                            .clone()
                            .unwrap_or_else(|| first.stable_key.clone()),
                        canonical_url: first.canonical_url.clone(),
                        upstream_id: first.upstream_id.clone(),
                        provider_payload: Vec::new(),
                    };
                    if let Ok(upd) = self
                        .manga_update(
                            ctx,
                            v2::MangaUpdateRequest {
                                source_id: req.source_id.clone(),
                                manga: Some(target),
                                fetch_details: true,
                                fetch_chapters: true,
                                ..Default::default()
                            },
                        )
                        .await
                    {
                        checks.push(v2::DiagnosticCheck {
                            name: "manga_update".to_owned(),
                            passed: !upd.chapters.is_empty(),
                            summary: format!("Loaded {} chapters", upd.chapters.len()),
                            duration_ms: 0,
                            error: None,
                        });
                    }
                }
                Ok(_) => checks.push(v2::DiagnosticCheck {
                    name: "popular_listing".to_owned(),
                    passed: false,
                    summary: "Popular listing returned 0 items".to_owned(),
                    duration_ms: 0,
                    error: None,
                }),
                Err(err) => checks.push(v2::DiagnosticCheck {
                    name: "popular_listing".to_owned(),
                    passed: false,
                    summary: err.to_string(),
                    duration_ms: 0,
                    error: match err {
                        SdkError::Diagnostic(d) => Some(*d),
                        _ => None,
                    },
                }),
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

fn json_num_str(val: Option<&serde_json::Value>) -> Option<String> {
    let v = val?;
    match v {
        serde_json::Value::String(s) => normalize_decimal_str(s),
        serde_json::Value::Number(n) => normalize_decimal_str(&n.to_string()),
        _ => None,
    }
}

fn tag_slug(raw: &str) -> String {
    let lower: String = raw
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || c.is_whitespace() || *c == '-')
        .collect();
    lower.split_whitespace().collect::<Vec<_>>().join("-")
}

/// Shared helper to ensure MangaK themes return `Arc<dyn Source>` easily if needed.
pub fn into_shared(theme: MangaKTheme) -> Arc<MangaKTheme> {
    Arc::new(theme)
}
