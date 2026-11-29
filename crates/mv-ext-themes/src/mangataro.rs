//! Shared `MangaTaro` WordPress + `/auth/*` JSON theme engine.

use crate::date::parse_date;
use crate::filter::{
    FilterValues, filter_checkbox, filter_group, filter_header, filter_select, filter_separator,
    filter_sort, filter_text,
};
use mv_ext_html::{strip_html_to_text, unescape_html_recursive};
use mv_ext_http::{HttpConfig, HttpRequest, MvHttpClient, path_and_query};
use mv_ext_sdk::{
    ChapterInfoBuilder, ImageBoxStream, MangaDetailsBuilder, RequestCtx, SdkError, SdkResult,
    Source, async_trait, parse_work_type, v2,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use url::Url;

#[derive(Clone)]
pub struct MangaTaroConfig {
    pub source_id: String,
    pub name: String,
    pub display_name: String,
    pub lang: String,
    pub base_url: String,
    pub is_nsfw: bool,
    pub chapter_token_salt: String,
    pub language_filter: String,
    pub static_tags: Vec<(String, String)>,
    pub http: HttpConfig,
}

impl MangaTaroConfig {
    pub fn new(
        source_id: impl Into<String>,
        name: impl Into<String>,
        base_url: &str,
    ) -> SdkResult<Self> {
        let name_str = name.into();
        let http = HttpConfig::new(base_url)?;
        Ok(Self {
            source_id: source_id.into(),
            display_name: name_str.clone(),
            name: name_str,
            lang: "en".to_owned(),
            base_url: base_url.trim_end_matches('/').to_owned(),
            is_nsfw: false,
            chapter_token_salt: "mng_ch_".to_owned(),
            language_filter: "en".to_owned(),
            static_tags: Vec::new(),
            http,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MangaRefPayload {
    id: String,
    slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AuthSearchResponseDto {
    #[serde(default)]
    results: Vec<AuthSearchItemDto>,
}

#[derive(Debug, Deserialize)]
struct AuthSearchItemDto {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    thumbnail: String,
    #[serde(default, rename = "type")]
    work_type: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct LoadItemDto {
    #[serde(default, deserialize_with = "de_id_string")]
    id: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    cover: String,
    #[serde(default, rename = "type")]
    work_type: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    status: String,
}

fn de_id_string<'de, D>(de: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(de)?;
    Ok(match v {
        serde_json::Value::String(s) => s,
        serde_json::Value::Number(n) => n.to_string(),
        _ => String::new(),
    })
}

#[derive(Debug, Deserialize)]
struct WpRendered {
    #[serde(default)]
    rendered: String,
}

#[derive(Debug, Deserialize)]
struct WpMediaDto {
    #[serde(default)]
    source_url: String,
}

#[derive(Debug, Deserialize)]
struct WpTermDto {
    #[serde(default)]
    name: String,
    #[serde(default)]
    taxonomy: String,
}

#[derive(Debug, Deserialize)]
struct WpEmbeddedDto {
    #[serde(default, rename = "wp:featuredmedia")]
    featured_media: Vec<WpMediaDto>,
    #[serde(default, rename = "wp:term")]
    terms: Vec<Vec<WpTermDto>>,
}

#[derive(Debug, Deserialize)]
struct WpMangaDto {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    slug: String,
    #[serde(default, rename = "type")]
    work_type: String,
    #[serde(default)]
    title: Option<WpRendered>,
    #[serde(default)]
    content: Option<WpRendered>,
    #[serde(default, rename = "_embedded")]
    embedded: Option<WpEmbeddedDto>,
}

#[derive(Debug, Deserialize)]
struct ChapterPageDto {
    #[serde(default)]
    chapters: Vec<ChapterDto>,
    #[serde(default)]
    has_more: bool,
}

#[derive(Debug, Deserialize)]
struct ChapterDto {
    url: Option<String>,
    chapter: Option<String>,
    title: Option<String>,
    date: Option<String>,
    language: Option<String>,
    group_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChapterContentDto {
    #[serde(default)]
    images: Vec<String>,
}

pub struct MangaTaroTheme {
    cfg: MangaTaroConfig,
    http: MvHttpClient,
    clock_offset_secs: AtomicI64,
}

impl MangaTaroTheme {
    pub fn new(cfg: MangaTaroConfig) -> SdkResult<Self> {
        Self::with_state_dir(cfg, None)
    }

    pub fn with_state_dir(cfg: MangaTaroConfig, state_dir: Option<&Path>) -> SdkResult<Self> {
        let http = MvHttpClient::with_state_dir(cfg.http.clone(), state_dir)?;
        Ok(Self {
            cfg,
            http,
            clock_offset_secs: AtomicI64::new(0),
        })
    }

    fn build_filters(&self) -> Vec<v2::FilterDef> {
        let mut defs = vec![
            filter_header(
                "search_note",
                "Note: Filters are ignored on text search unless 'Apply filters to Text Search' is checked.",
            ),
            filter_checkbox(
                "search_with_filters",
                "Apply filters to Text Search",
                "true",
            ),
            filter_separator("search_sep"),
            filter_sort(
                "sort",
                "Sort",
                &[
                    ("Latest Updates", "post"),
                    ("Release Date", "release"),
                    ("Title A-Z", "title"),
                    ("Popular", "popular"),
                ],
                0,
                false,
            ),
            filter_select(
                "type",
                "Type",
                &[
                    ("All", ""),
                    ("Manga", "Manga"),
                    ("Manhwa", "Manhwa"),
                    ("Manhua", "Manhua"),
                ],
            ),
            filter_select(
                "status",
                "Status",
                &[
                    ("All", ""),
                    ("Ongoing", "Ongoing"),
                    ("Completed", "Completed"),
                    ("Hiatus", "Hiatus"),
                ],
            ),
            filter_text("year", "Release Year"),
            filter_select("tag_match", "Tag Match", &[("Any", "any"), ("All", "all")]),
        ];
        if !self.cfg.static_tags.is_empty() {
            let children = self
                .cfg
                .static_tags
                .iter()
                .map(|(label, id)| filter_checkbox(&format!("tags/{id}"), label, id))
                .collect();
            defs.push(filter_group("tags", "Tags", children));
        }
        defs
    }

    fn decode_manga_ref(&self, mref: &v2::MangaRef) -> SdkResult<MangaRefPayload> {
        if !mref.provider_payload.is_empty()
            && let Ok(p) = serde_json::from_slice::<MangaRefPayload>(&mref.provider_payload)
            && !p.id.is_empty()
            && !p.slug.is_empty()
        {
            return Ok(p);
        }
        if let Some(id) = mref.upstream_id.as_deref().filter(|s| !s.is_empty()) {
            let slug = slug_from_url(&mref.canonical_url)
                .unwrap_or_else(|| mref.stable_key.trim_matches('/').to_owned());
            if !slug.is_empty() {
                return Ok(MangaRefPayload {
                    id: id.to_owned(),
                    slug,
                    group: None,
                    status: None,
                    work_type: None,
                });
            }
        }
        if let Ok(p) = serde_json::from_str::<MangaRefPayload>(&mref.stable_key)
            && !p.id.is_empty()
        {
            return Ok(p);
        }
        Err(SdkError::InvalidArgument(
            "MangaTaro MangaRef missing upstream_id / provider_payload".into(),
        ))
    }

    async fn list_impl(
        &self,
        ctx: &RequestCtx,
        kind: &str,
        page: i32,
        query: &str,
        filters: &[v2::FilterChange],
    ) -> SdkResult<v2::ListingResponse> {
        let page = page.max(1);
        let fv = FilterValues::new(filters);
        let search_with_filters = fv
            .checked("search_with_filters")
            .unwrap_or_else(|| ctx.prefs().get_bool("search_with_filters").unwrap_or(false));

        if kind == "search" && !query.trim().is_empty() && !search_with_filters {
            let url = format!("{}/auth/search", self.cfg.base_url);
            let body = serde_json::json!({
                "query": query.trim(),
                "limit": 25
            });
            let data: AuthSearchResponseDto = self
                .http
                .post_json_decode(ctx, &url, &body, "search.results")
                .await?;

            let mangas = data
                .results
                .into_iter()
                .filter(|item| item.work_type != "Novel")
                .map(|item| {
                    let id_str = item.id.to_string();
                    let canonical = format!("{}/manga/{}", self.cfg.base_url, item.slug);
                    let payload = serde_json::to_vec(&MangaRefPayload {
                        id: id_str.clone(),
                        slug: item.slug.clone(),
                        group: None,
                        status: (!item.status.trim().is_empty()).then(|| item.status.clone()),
                        work_type: (!item.work_type.trim().is_empty())
                            .then(|| item.work_type.clone()),
                    })
                    .unwrap_or_default();
                    let mut b = MangaDetailsBuilder::new(
                        item.slug,
                        canonical,
                        unescape_html_recursive(&item.title),
                    )
                    .upstream_id(id_str)
                    .status_str(&item.status)
                    .work_type_str(&item.work_type)
                    .provider_payload(payload);
                    let desc = strip_html_to_text(&item.description);
                    if !desc.is_empty() {
                        b = b.synopsis(desc);
                    }
                    if !item.thumbnail.is_empty()
                        && let Some(cover) = self.http.resolve_url(&item.thumbnail)
                    {
                        b = b.add_cover(cover, Some("front".to_owned()));
                    }
                    b.build()
                })
                .collect();

            return Ok(v2::ListingResponse {
                mangas,
                has_next_page: false,
                next_cursor: String::new(),
                meta: None,
            });
        }

        let (mut sort_key, mut direction) = ("post", "desc");
        if kind == "popular" {
            sort_key = "popular";
            direction = "desc";
        } else if kind == "latest" {
            sort_key = "post";
            direction = "desc";
        } else if let Some((idx, asc)) = fv.sort("sort") {
            let keys = ["post", "release", "title", "popular"];
            if let Some(k) = keys.get(idx) {
                sort_key = k;
                direction = if asc { "asc" } else { "desc" };
            }
        }

        let mut types = Vec::new();
        let mut statuses = Vec::new();
        let mut years = Vec::new();
        let mut genres = Vec::new();
        let mut match_mode = "any";

        if kind == "search" {
            if let Some(t) = fv.select_value(
                "type",
                &[
                    ("All", ""),
                    ("Manga", "Manga"),
                    ("Manhwa", "Manhwa"),
                    ("Manhua", "Manhua"),
                ],
            ) {
                types.push(t.to_owned());
            }
            if let Some(s) = fv.select_value(
                "status",
                &[
                    ("All", ""),
                    ("Ongoing", "Ongoing"),
                    ("Completed", "Completed"),
                    ("Hiatus", "Hiatus"),
                ],
            ) {
                statuses.push(s.to_owned());
            }
            if let Some(y_str) = fv.text("year")
                && let Ok(y) = y_str.parse::<i32>()
            {
                years.push(y);
            }
            for tag_id in fv.group_checked("tags/") {
                let parsed = tag_id.parse::<i64>().map_err(|_| {
                    SdkError::InvalidArgument(format!("invalid MangaTaro tag ID '{tag_id}'"))
                })?;
                genres.push(parsed);
            }
            if let Some(m) = fv.select_value("tag_match", &[("Any", "any"), ("All", "all")]) {
                match_mode = m;
            }
        }

        let body = serde_json::json!({
            "page": page,
            "search": query.trim(),
            "years": serde_json::to_string(&years).unwrap_or_else(|_| "[]".to_owned()),
            "genres": serde_json::to_string(&genres).unwrap_or_else(|_| "[]".to_owned()),
            "types": serde_json::to_string(&types).unwrap_or_else(|_| "[]".to_owned()),
            "statuses": serde_json::to_string(&statuses).unwrap_or_else(|_| "[]".to_owned()),
            "sort": format!("{sort_key}_{direction}"),
            "genreMatchMode": match_mode,
        });

        let load_url = format!("{}/wp-json/manga/v1/load", self.cfg.base_url);
        let items: Vec<LoadItemDto> = self
            .http
            .post_json_decode(ctx, &load_url, &body, "listing.items")
            .await?;

        let raw_len = items.len();
        let mangas = items
            .into_iter()
            .filter(|dto| dto.work_type != "Novel" && !dto.url.is_empty())
            .filter_map(|dto| {
                let slug = slug_from_url(&dto.url)?;
                let canonical = format!("{}/manga/{slug}", self.cfg.base_url);
                let payload = serde_json::to_vec(&MangaRefPayload {
                    id: dto.id.clone(),
                    slug: slug.clone(),
                    group: None,
                    status: (!dto.status.trim().is_empty()).then(|| dto.status.clone()),
                    work_type: (!dto.work_type.trim().is_empty()).then(|| dto.work_type.clone()),
                })
                .unwrap_or_default();
                let mut b =
                    MangaDetailsBuilder::new(slug, canonical, unescape_html_recursive(&dto.title))
                        .upstream_id(dto.id)
                        .status_str(&dto.status)
                        .work_type_str(&dto.work_type)
                        .provider_payload(payload);
                let desc = strip_html_to_text(&dto.description);
                if !desc.is_empty() {
                    b = b.synopsis(desc);
                }
                if !dto.cover.is_empty()
                    && let Some(cover) = self.http.resolve_url(&dto.cover)
                {
                    b = b.add_cover(cover, Some("front".to_owned()));
                }
                Some(b.build())
            })
            .collect();

        Ok(v2::ListingResponse {
            mangas,
            has_next_page: raw_len == 24,
            next_cursor: String::new(),
            meta: None,
        })
    }

    async fn fetch_chapter_page(
        &self,
        ctx: &RequestCtx,
        payload: &MangaRefPayload,
        offset: usize,
    ) -> SdkResult<ChapterPageDto> {
        for attempt in 0..2 {
            let offset_secs = self.clock_offset_secs.load(Ordering::Relaxed);
            let now_ts = chrono::Utc::now().timestamp() + offset_secs;
            let now_dt =
                chrono::DateTime::from_timestamp(now_ts, 0).unwrap_or_else(chrono::Utc::now);
            let token = chapter_token(now_dt, &self.cfg.chapter_token_salt);

            let query_str = {
                let mut ser = url::form_urlencoded::Serializer::new(String::new());
                ser.append_pair("manga_id", &payload.id);
                ser.append_pair("offset", &offset.to_string());
                ser.append_pair("limit", "500");
                ser.append_pair("order", "DESC");
                ser.append_pair("_t", &token);
                ser.append_pair("_ts", &now_ts.to_string());
                if let Some(group) = payload.group {
                    ser.append_pair("group_id", &group.to_string());
                }
                ser.finish()
            };

            let url = format!("{}/auth/manga-chapters?{query_str}", self.cfg.base_url);
            let resp = self
                .http
                .send(ctx, HttpRequest::get(&url).allow_error_status(true))
                .await?;

            if attempt == 0
                && resp.status == 403
                && let Some(date_hdr) = resp.header("date")
                && let Ok(server_dt) = chrono::DateTime::parse_from_rfc2822(date_hdr)
            {
                let skew = server_dt.timestamp() - chrono::Utc::now().timestamp();
                self.clock_offset_secs.store(skew, Ordering::Relaxed);
                continue;
            }

            if !resp.is_success() {
                let kind = if resp.status == 401 || resp.status == 403 {
                    v2::IssueKind::CryptoOrSigningBroken
                } else {
                    v2::IssueKind::UpstreamServerError
                };
                return Err(SdkError::from(
                    ctx.error(
                        kind,
                        "chapter_fetch_failed",
                        format!("MangaTaro chapter endpoint returned HTTP {}", resp.status),
                    )
                    .upstream_status(i32::from(resp.status))
                    .context("subsystem", "chapter_token")
                    .context("url_path", path_and_query(&url))
                    .build(),
                ));
            }

            return resp.json(ctx, "manga.chapters");
        }

        Err(SdkError::from(
            ctx.error(
                v2::IssueKind::CryptoOrSigningBroken,
                "clock_sync_failed",
                "MangaTaro chapter clock synchronization failed",
            )
            .context("subsystem", "chapter_token")
            .build(),
        ))
    }
}

#[async_trait]
impl Source for MangaTaroTheme {
    fn info(&self) -> v2::SourceInfo {
        let mut caps = vec![
            v2::Capability::Popular as i32,
            v2::Capability::Latest as i32,
            v2::Capability::Search as i32,
            v2::Capability::MangaUpdate as i32,
            v2::Capability::PageList as i32,
            v2::Capability::ImageStream as i32,
            v2::Capability::StaticFilters as i32,
        ];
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
            is_configurable: false,
            is_nsfw: self.cfg.is_nsfw,
            capabilities: caps,
            static_filters: self.build_filters(),
            preferences: Vec::new(),
            filter_schema_revision: "1".to_owned(),
            requires_antibot: self.cfg.http.antibot_enabled,
            requires_browser: false,
            allowed_hosts: self.cfg.http.allowed_antibot_hosts.clone(),
        }
    }

    async fn popular_manga(
        &self,
        ctx: &RequestCtx,
        req: v2::ListingRequest,
    ) -> SdkResult<v2::ListingResponse> {
        self.list_impl(ctx, "popular", req.page, "", &[]).await
    }

    async fn latest_updates(
        &self,
        ctx: &RequestCtx,
        req: v2::ListingRequest,
    ) -> SdkResult<v2::ListingResponse> {
        self.list_impl(ctx, "latest", req.page, "", &[]).await
    }

    async fn search_manga(
        &self,
        ctx: &RequestCtx,
        req: v2::SearchRequest,
    ) -> SdkResult<v2::ListingResponse> {
        self.list_impl(ctx, "search", req.page, &req.query, &req.filters)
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
        let payload = self.decode_manga_ref(&mref)?;

        let manga_out = if req.fetch_details {
            let url = format!(
                "{}/wp-json/wp/v2/manga/{}?_embed=",
                self.cfg.base_url, payload.id
            );
            let wp: WpMangaDto = self.http.get_json(ctx, &url, "manga.details").await?;

            let slug = if wp.slug.is_empty() {
                payload.slug.clone()
            } else {
                wp.slug
            };
            let id_str = if wp.id > 0 {
                wp.id.to_string()
            } else {
                payload.id.clone()
            };
            let canonical = format!("{}/manga/{slug}", self.cfg.base_url);
            let title = wp
                .title
                .map(|t| unescape_html_recursive(&t.rendered))
                .unwrap_or_default();
            let raw_payload = serde_json::to_vec(&MangaRefPayload {
                id: id_str.clone(),
                slug: slug.clone(),
                group: payload.group,
                status: payload.status.clone(),
                work_type: payload.work_type.clone(),
            })
            .unwrap_or_default();

            let mut derived_work_type = v2::WorkType::Unknown;
            let mut tags = Vec::new();
            let mut authors = Vec::new();
            if let Some(emb) = wp.embedded {
                let cover_url = emb
                    .featured_media
                    .first()
                    .map(|m| m.source_url.clone())
                    .filter(|u| !u.is_empty());
                for group in emb.terms {
                    for term in group {
                        let name = unescape_html_recursive(&term.name);
                        if name.is_empty() {
                            continue;
                        }
                        match term.taxonomy.as_str() {
                            "post_tag" => {
                                if derived_work_type == v2::WorkType::Unknown {
                                    let candidate = parse_work_type(&name);
                                    if matches!(
                                        candidate,
                                        v2::WorkType::Manga
                                            | v2::WorkType::Manhwa
                                            | v2::WorkType::Manhua
                                            | v2::WorkType::Webtoon
                                            | v2::WorkType::Doujinshi
                                            | v2::WorkType::Oneshot
                                    ) {
                                        derived_work_type = candidate;
                                    }
                                }
                                tags.push(name);
                            }
                            "manga_author" => {
                                authors.push(name);
                            }
                            _ => {}
                        }
                    }
                }
                if derived_work_type == v2::WorkType::Unknown
                    && let Some(wt) = payload.work_type.as_deref()
                {
                    derived_work_type = parse_work_type(wt);
                }
                if derived_work_type == v2::WorkType::Unknown {
                    derived_work_type = parse_work_type(&wp.work_type);
                }

                let mut b = MangaDetailsBuilder::new(slug, canonical, title)
                    .upstream_id(id_str)
                    .work_type(derived_work_type)
                    .provider_payload(raw_payload)
                    .initialized(true);
                if let Some(st) = payload.status.as_deref() {
                    b = b.status_str(st);
                }
                if let Some(content) = wp.content {
                    let synopsis = strip_html_to_text(&content.rendered);
                    if !synopsis.is_empty() {
                        b = b.synopsis(synopsis);
                    }
                }
                if let Some(url) = cover_url {
                    b = b.add_cover(url, Some("front".to_owned()));
                }
                for tag in tags {
                    b = b.add_term(v2::TermNamespace::Genre, tag);
                }
                for author in authors {
                    b = b.add_credit(v2::CreditRole::Author, author);
                }
                Some(b.build())
            } else {
                if let Some(wt) = payload.work_type.as_deref() {
                    derived_work_type = parse_work_type(wt);
                }
                if derived_work_type == v2::WorkType::Unknown {
                    derived_work_type = parse_work_type(&wp.work_type);
                }
                let mut b = MangaDetailsBuilder::new(slug, canonical, title)
                    .upstream_id(id_str)
                    .work_type(derived_work_type)
                    .provider_payload(raw_payload)
                    .initialized(true);
                if let Some(st) = payload.status.as_deref() {
                    b = b.status_str(st);
                }
                if let Some(content) = wp.content {
                    let synopsis = strip_html_to_text(&content.rendered);
                    if !synopsis.is_empty() {
                        b = b.synopsis(synopsis);
                    }
                }
                Some(b.build())
            }
        } else {
            None
        };

        let mut chapters_out = Vec::new();
        if req.fetch_chapters {
            let mut offset = 0;
            let mut raw_chapters = Vec::new();
            loop {
                let page = self.fetch_chapter_page(ctx, &payload, offset).await?;
                let count = page.chapters.len();
                raw_chapters.extend(page.chapters);
                if !page.has_more || count == 0 {
                    break;
                }
                offset += count;
            }

            for ch in raw_chapters {
                let language = ch.language.as_deref().unwrap_or_default();
                if !self.cfg.language_filter.is_empty()
                    && !language.eq_ignore_ascii_case(&self.cfg.language_filter)
                {
                    continue;
                }
                let Some(canonical) = ch
                    .url
                    .as_deref()
                    .and_then(|url| self.http.resolve_url(url.trim_end_matches('/')))
                else {
                    ctx.warn(
                        "missing_chapter_url",
                        "chapter.canonical_url",
                        "MangaTaro chapter has no reader URL",
                    );
                    continue;
                };
                let stable_key = path_and_query(&canonical);
                let number = ch.chapter.as_deref().unwrap_or_default().trim();
                let mut name = if number.is_empty() {
                    "Chapter".to_owned()
                } else {
                    format!("Chapter {number}")
                };
                if let Some(title) = ch.title.as_deref().filter(|title| !is_placeholder(title)) {
                    name.push_str(": ");
                    name.push_str(&unescape_html_recursive(title));
                }

                let mut b = ChapterInfoBuilder::new(stable_key, canonical, name)
                    .chapter_number(number)
                    .language_code(language);
                if let Some(group) = ch
                    .group_name
                    .as_deref()
                    .filter(|group| !is_placeholder(group))
                {
                    b = b.add_scanlator(unescape_html_recursive(group));
                }
                if let Some(ts) = ch.date.as_deref().and_then(parse_date) {
                    b = b.published_at_ms(ts);
                }
                chapters_out.push(b.build());
            }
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
        let raw_url = if !cref.canonical_url.is_empty() {
            &cref.canonical_url
        } else {
            &cref.stable_key
        };
        let chapter_id = extract_chapter_id(raw_url).ok_or_else(|| {
            SdkError::InvalidArgument(format!("invalid MangaTaro chapter URL '{raw_url}'"))
        })?;

        let url = format!(
            "{}/auth/chapter-content?chapter_id={}",
            self.cfg.base_url, chapter_id
        );
        let data: ChapterContentDto = self.http.get_json(ctx, &url, "chapter.pages").await?;
        if data.images.is_empty() {
            return Err(SdkError::from(
                ctx.error(
                    v2::IssueKind::SiteLayoutChanged,
                    "empty_pages",
                    "MangaTaro chapter-content returned 0 images",
                )
                .context("url_path", path_and_query(&url))
                .build(),
            ));
        }

        let headers = HashMap::from([("Referer".to_owned(), format!("{}/", self.cfg.base_url))]);
        let pages = data
            .images
            .into_iter()
            .filter_map(|u| self.http.resolve_url(&u))
            .enumerate()
            .map(|(idx, image_url)| v2::PageInfo {
                index: i32::try_from(idx).unwrap_or(i32::MAX),
                page_url: None,
                image_url: Some(image_url),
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

        self.http
            .fetch_image_stream(ctx, &raw_url, Some(&referer), &[])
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
        let payload = self.decode_manga_ref(&m)?;
        Ok(v2::UrlResponse {
            url: format!("{}/manga/{}", self.cfg.base_url, payload.slug),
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
        let raw = if !c.canonical_url.is_empty() {
            &c.canonical_url
        } else {
            &c.stable_key
        };
        let url = self
            .http
            .resolve_url(raw)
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
        let mut checks = vec![self.http.probe_reachability(ctx, &self.cfg.base_url).await];
        if req.depth == v2::DiagnosticDepth::Deep as i32 && checks[0].passed {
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
                        provider_payload: first.provider_payload.clone(),
                    };
                    match self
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

fn is_placeholder(raw: &str) -> bool {
    let t = raw.trim();
    t.is_empty() || t == "N/A" || t == "—"
}

fn slug_from_url(raw: &str) -> Option<String> {
    let path = if let Ok(u) = Url::parse(raw) {
        u.path().to_owned()
    } else {
        raw.split('?').next().unwrap_or(raw).to_owned()
    };
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if (parts.len() == 2 && parts[0] == "manga") || (parts.len() == 3 && parts[0] == "read") {
        let slug = parts[1].trim();
        return (!slug.is_empty()).then(|| slug.to_owned());
    }
    None
}

fn extract_chapter_id(raw: &str) -> Option<String> {
    let path = if let Ok(u) = Url::parse(raw) {
        u.path().to_owned()
    } else {
        raw.split('?').next().unwrap_or(raw).to_owned()
    };
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    let id = last.rsplit('-').next().unwrap_or(last).trim();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_owned())
}

/// Computes MangaTaro's 16-char MD5 chapter request token (`md5("{unix}{salt}{YYYYMMDDHH}")[..16]`).
#[must_use]
pub fn chapter_token(now_utc: chrono::DateTime<chrono::Utc>, salt: &str) -> String {
    let input = format!(
        "{}{salt}{}",
        now_utc.timestamp(),
        now_utc.format("%Y%m%d%H")
    );
    md5_hex(input.as_bytes())[..16].to_owned()
}

/// Self-contained RFC 1321 MD5 digest (hex lowercase) for MangaTaro chapter tokens.
#[must_use]
pub fn md5_hex(input: &[u8]) -> String {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x6745_2301u32,
        0xefcd_ab89u32,
        0x98ba_dcfeu32,
        0x1032_5476u32,
    );

    let (chunks, _) = msg.as_chunks::<64>();
    for chunk in chunks {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            let off = i * 4;
            *w = u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(SHIFTS[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn extracts_slug_and_chapter_id() {
        assert_eq!(
            slug_from_url("https://mangataro.org/manga/my-series/").as_deref(),
            Some("my-series")
        );
        assert_eq!(
            slug_from_url("/read/my-series/ch-1-9988").as_deref(),
            Some("my-series")
        );
        assert_eq!(
            extract_chapter_id("https://mangataro.org/read/my-series/ch-12-54321/").as_deref(),
            Some("54321")
        );
    }
}
