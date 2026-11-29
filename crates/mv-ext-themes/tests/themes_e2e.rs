//! End-to-end integration tests for `MadaraTheme`, `MangaKTheme`, and `MangaTaroTheme`
//! using in-process `axum` mock servers.

use axum::Router;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use futures::StreamExt;
use mv_ext_sdk::{HostServicesSlot, Preferences, Redactor, RequestCtx, Source, WorkerEnv, v2};
use mv_ext_themes::{
    AuthorMapping, ChapterMode, MadaraConfig, MadaraTheme, MangaKConfig, MangaKTheme,
    MangaTaroConfig, MangaTaroTheme, QualityMode,
};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn make_ctx(
    cache_dir: Option<std::path::PathBuf>,
    prefs_map: HashMap<String, v2::PreferenceValue>,
) -> RequestCtx {
    let env = WorkerEnv {
        cache_dir,
        ..Default::default()
    };
    RequestCtx::new(
        "test-theme".to_owned(),
        Arc::new(env),
        Preferences::new(prefs_map, HashSet::new()),
        Redactor::default(),
        Arc::new(HostServicesSlot::new(None)),
    )
}

#[tokio::test]
async fn madara_ajax_fallback_and_no_ajax_quality_sections_work() {
    #[derive(Clone, Default)]
    struct MadaraState {
        admin_ajax_calls: Arc<AtomicUsize>,
        new_ajax_calls: Arc<AtomicUsize>,
    }

    let state = MadaraState::default();
    let app = Router::new()
        .route(
            "/",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.get("post_type").map(String::as_str) == Some("wp-manga") && q.get("s").is_some_and(String::is_empty) {
                    return r#"
                        <html><body>
                          <input type="checkbox" name="genre[]" id="g1" value="action">
                          <label for="g1">Action</label>
                          <input type="checkbox" name="genre[]" id="g2" value="romance">
                          <label for="g2">Romance</label>
                        </body></html>
                    "#
                    .into_response();
                }
                StatusCode::OK.into_response()
            }),
        )
        .route(
            "/series/",
            get(|| async {
                r#"
                <html><body>
                  <div class="page-item-detail">
                    <div class="item-thumb"><img data-src="/wp-content/uploads/2026/cover.jpg" alt="Ignored"></div>
                    <div class="post-title"><h3><a href="/series/alpha/">Alpha Series</a></h3></div>
                  </div>
                  <div class="wp-pagenavi"><a class="nextpostslink" href="/series/page/2/">Next</a></div>
                </body></html>
                "#
            }),
        )
        .route(
            "/series/alpha/",
            get(|| async {
                r##"
                <html><head><title>Alpha Series</title></head><body>
                  <div class="post-title"><h1>Alpha Series</h1></div>
                  <div class="summary_image"><img src="/wp-content/uploads/2026/alpha.jpg"></div>
                  <div class="author-content"><a href="#">Heroine</a></div>
                  <div class="artist-content"><a href="#">ArtistOne</a></div>
                  <div class="genres-content"><a href="#">Action</a><a href="#">Comedy</a></div>
                  <div class="tags-content"><a href="#">TagOne</a></div>
                  <div class="summary__content"><p>Clean prose &amp; summary.</p></div>
                  <div class="post-content_item">
                    <div class="summary-heading">Status</div>
                    <div class="summary-content">On Hold</div>
                  </div>
                  <div class="post-content_item">
                    <div class="summary-heading">Type</div>
                    <div class="summary-content">Manhwa</div>
                  </div>
                  <div class="post-content_item">
                    <div class="summary-heading">Release</div>
                    <div class="summary-content">2025</div>
                  </div>
                  <div id="manga-chapters-holder" data-id="99"></div>
                </body></html>
                "##
            }),
        )
        .route(
            "/series/beta/",
            get(|| async {
                r##"
                <html><body>
                  <div class="post-title"><h1>Beta Series</h1></div>
                  <div class="post-content_item">
                    <div class="summary-heading">Status</div>
                    <div class="summary-content">Cancelled</div>
                  </div>
                  <ul class="main">
                    <li class="has-child"><a class="has-child" href="#">Full Quality</a>
                      <ul>
                        <li class="wp-manga-chapter">
                          <a href="/series/beta/full-quality-vol/chapter-003_1/">Chapter 3</a>
                          <span class="chapter-release-date"><i><img alt="June 1, 2026" src="/new.png"></i></span>
                        </li>
                      </ul>
                    </li>
                    <li class="has-child"><a class="has-child" href="#">High Quality</a>
                      <ul>
                        <li class="wp-manga-chapter">
                          <a href="/series/beta/chapter-3/">Chapter 3</a>
                          <span class="chapter-release-date">June 1, 2026</span>
                        </li>
                        <li class="wp-manga-chapter">
                          <a href="/series/beta/chapter-4/">Chapter 4</a>
                          <span class="chapter-release-date">June 2, 2026</span>
                        </li>
                      </ul>
                    </li>
                  </ul>
                </body></html>
                "##
            }),
        )
        .route(
            "/wp-admin/admin-ajax.php",
            post(|State(s): State<MadaraState>| async move {
                s.admin_ajax_calls.fetch_add(1, Ordering::SeqCst);
                (StatusCode::BAD_REQUEST, "use new endpoint")
            }),
        )
        .route(
            "/series/alpha/ajax/chapters/",
            post(|State(s): State<MadaraState>| async move {
                s.new_ajax_calls.fetch_add(1, Ordering::SeqCst);
                r#"
                <li class="wp-manga-chapter">
                  <a href="/series/alpha/chapter-12-5/?style=paged">Chapter 12.5</a>
                  <span class="chapter-release-date">June 5, 2026</span>
                </li>
                "#
            }),
        )
        .route(
            "/series/alpha/chapter-12-5/",
            get(|| async {
                r#"
                <html><body>
                  <div class="page-break"><img data-src="/wp-content/uploads/2026/01.jpg"></div>
                  <noscript><div class="page-break"><img src="/ignored.jpg"></div></noscript>
                  <div class="page-break"><img id="image-99999" src="/ignored2.jpg"></div>
                </body></html>
                "#
            }),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let dir = tempdir().unwrap();
    let ctx = make_ctx(Some(dir.path().to_path_buf()), HashMap::new());

    // 1) AjaxWithFallback + dynamic genres + AuthorAsCharacters + wp_cdn_host
    let mut cfg = MadaraConfig::new("madara-ajax", "Madara Ajax", &base).unwrap();
    cfg.manga_sub_path = "series".to_owned();
    cfg.chapter_mode = ChapterMode::AjaxWithFallback;
    cfg.author_mapping = AuthorMapping::AuthorAsCharacters;
    cfg.append_style_list = true;
    cfg.dynamic_genres = true;
    cfg.wp_cdn_host = Some("i0.wp.com".to_owned());

    let theme = MadaraTheme::new(cfg).unwrap();
    let filters = theme
        .get_filters(&ctx, v2::FiltersRequest::default())
        .await
        .unwrap();
    let genres_group = filters
        .filters
        .iter()
        .find(|f| f.id == "genres")
        .expect("dynamic genres");
    assert_eq!(genres_group.children.len(), 2);

    let pop = theme
        .popular_manga(
            &ctx,
            v2::ListingRequest {
                page: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(pop.has_next_page);
    assert_eq!(pop.mangas[0].title, "Alpha Series");

    let upd = theme
        .manga_update(
            &ctx,
            v2::MangaUpdateRequest {
                manga: Some(v2::MangaRef {
                    stable_key: "/series/alpha/".to_owned(),
                    ..Default::default()
                }),
                fetch_details: true,
                fetch_chapters: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let details = upd.manga.unwrap();
    assert_eq!(details.status, v2::WorkStatus::OnHiatus as i32);
    assert_eq!(details.work_type, v2::WorkType::Manhwa as i32);
    assert_eq!(details.release_year, Some(2025));
    assert_eq!(details.synopsis.as_deref(), Some("Clean prose & summary."));
    assert!(
        details
            .terms
            .iter()
            .any(|t| t.namespace == v2::TermNamespace::Character as i32 && t.name == "Heroine")
    );
    assert!(
        details
            .credits
            .iter()
            .any(|c| c.role == v2::CreditRole::Artist as i32 && c.name == "ArtistOne")
    );
    assert_eq!(state.admin_ajax_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.new_ajax_calls.load(Ordering::SeqCst), 1);
    assert_eq!(upd.chapters.len(), 1);
    assert_eq!(upd.chapters[0].chapter_number.as_deref(), Some("12.5"));
    assert!(upd.chapters[0].canonical_url.ends_with("?style=list"));

    let pages = theme
        .page_list(
            &ctx,
            v2::PageListRequest {
                chapter: Some(v2::ChapterRef {
                    stable_key: "/series/alpha/chapter-12-5/".to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(pages.pages.len(), 1);
    assert!(
        pages.pages[0]
            .image_url
            .as_deref()
            .unwrap()
            .starts_with("https://i0.wp.com/127.0.0.1/wp-content/uploads/")
    );

    // 2) MadaraNoAjax + GroupedQualitySections + Cancelled status
    let mut cfg2 = MadaraConfig::new("madara-noajax", "Madara NoAjax", &base).unwrap();
    cfg2.chapter_mode = ChapterMode::NoAjax;
    cfg2.quality_mode = QualityMode::GroupedQualitySections {
        pref_key: "image_quality".to_owned(),
    };
    let theme2 = MadaraTheme::new(cfg2).unwrap();
    let upd2 = theme2
        .manga_update(
            &ctx,
            v2::MangaUpdateRequest {
                manga: Some(v2::MangaRef {
                    stable_key: "/series/beta/".to_owned(),
                    ..Default::default()
                }),
                fetch_details: true,
                fetch_chapters: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(upd2.manga.unwrap().status, v2::WorkStatus::Cancelled as i32);
    // Chapter 3 has Full + High -> keeps Full; Chapter 4 only High -> keeps High fallback!
    assert_eq!(upd2.chapters.len(), 2);
    assert_eq!(upd2.chapters[0].quality_label.as_deref(), Some("Full"));
    assert_eq!(upd2.chapters[0].chapter_number.as_deref(), Some("3"));
    assert!(upd2.chapters[0].published_at_ms.is_some());
    assert_eq!(upd2.chapters[1].quality_label.as_deref(), Some("High"));
    assert_eq!(upd2.chapters[1].chapter_number.as_deref(), Some("4"));
}

#[tokio::test]
async fn mangak_theme_end_to_end_and_cdn_fallback() {
    let genres_broken = Arc::new(AtomicBool::new(false));
    let genres_broken_srv = Arc::clone(&genres_broken);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let base_for_srv = base.clone();

    let app = Router::new()
        .route("/", get(|| async { "ok" }))
        .route(
            "/api/genres",
            get(move || {
                let broken = genres_broken_srv.load(Ordering::SeqCst);
                async move {
                    if broken {
                        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
                    }
                    (
                        StatusCode::OK,
                        r#"{"data":{"items":[{"name":"Action","slug":"action"}]}}"#,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/api/titles/search",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q.get("exclude").map(String::as_str), Some("yaoi"));
                assert_eq!(q.get("q").map(String::as_str), Some("hero story"));
                r#"{"data":{"items":[{"id":"t1","url":"/manga/hero","name":"Hero Story","cover":"/c.jpg","status":"hiatus"}],"pagination":{"has_next":true}}}"#
            }),
        )
        .route(
            "/manga/hero",
            get(|| async {
                r#"
                <html><script id="__NEXT_DATA__" type="application/json">
                {
                  "props": {
                    "pageProps": {
                      "initialManga": {
                        "id": "t1",
                        "url": "/manga/hero",
                        "name": "Hero Story",
                        "cover": "/c.jpg",
                        "summary": "<p>Great story.</p>",
                        "status": "hiatus",
                        "type": {"name": "manhwa", "slug": "manhwa"},
                        "authors": [{"name": "Auth1", "slug": "auth1"}],
                        "demographics": [{"name": "Shounen", "slug": "shounen"}],
                        "genres": [{"name": "Action", "slug": "action"}],
                        "tags": [{"name": "Time Travel", "slug": "time-travel"}]
                      }
                    }
                  }
                }
                </script></html>
                "#
            }),
        )
        .route(
            "/api/titles/t1/chapters",
            get(|| async {
                r#"{"data":{"chapters":[
                    {"url":"/manga/hero/ch-1","name":"Chapter 1","updated_at":"2026-06-01T00:00:00Z","chapter_number":1},
                    {"url":"/manga/hero/ch-12-5","name":"Chapter 12.5","updated_at":"2026-06-02T00:00:00Z","chapter_number":"12.5"}
                ]}}"#
            }),
        )
        .route(
            "/manga/hero/ch-12-5",
            get(move || {
                let b = base_for_srv.clone();
                async move {
                    format!(
                        r#"<html><script id="__NEXT_DATA__" type="application/json">{{"props":{{"pageProps":{{"initialChapter":{{"images":["{b}/img/fail.jpg"]}}}}}}}}</script></html>"#
                    )
                }
            }),
        )
        .route("/img/fail.jpg", get(|| async { (StatusCode::BAD_GATEWAY, "cdn fail") }))
        .with_state(());

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let ctx = make_ctx(Some(dir.path().to_path_buf()), HashMap::new());
    let mut cfg = MangaKConfig::new("mangak", "MangaK", &base, &format!("{base}/api")).unwrap();
    cfg.default_blacklist = vec!["yaoi".to_owned()];

    let theme = MangaKTheme::new(cfg.clone()).unwrap();
    let filters = theme
        .get_filters(&ctx, v2::FiltersRequest::default())
        .await
        .unwrap();
    assert!(filters.filters.iter().any(|f| f.id == "genres"));

    // Simulate API failure -> fresh instance loads cached genres.json!
    genres_broken.store(true, Ordering::SeqCst);
    let theme_cached = MangaKTheme::new(cfg).unwrap();
    let filters_cached = theme_cached
        .get_filters(&ctx, v2::FiltersRequest::default())
        .await
        .unwrap();
    assert!(filters_cached.filters.iter().any(|f| f.id == "genres"));

    let search = theme
        .search_manga(
            &ctx,
            v2::SearchRequest {
                page: 1,
                query: "hero!@# story".to_owned(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(search.has_next_page);
    assert_eq!(search.mangas[0].status, v2::WorkStatus::OnHiatus as i32);

    let upd = theme
        .manga_update(
            &ctx,
            v2::MangaUpdateRequest {
                manga: Some(v2::MangaRef {
                    stable_key: "/manga/hero".to_owned(),
                    ..Default::default()
                }),
                fetch_details: true,
                fetch_chapters: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let d = upd.manga.unwrap();
    assert_eq!(d.work_type, v2::WorkType::Manhwa as i32);
    assert_eq!(d.synopsis.as_deref(), Some("Great story."));
    assert!(
        d.terms
            .iter()
            .any(|t| t.namespace == v2::TermNamespace::Demographic as i32 && t.name == "Shounen")
    );
    assert_eq!(upd.chapters[0].chapter_number.as_deref(), Some("12.5"));
    assert_eq!(upd.chapters[1].chapter_number.as_deref(), Some("1"));

    let pages = theme
        .page_list(
            &ctx,
            v2::PageListRequest {
                chapter: Some(v2::ChapterRef {
                    stable_key: "/manga/hero/ch-12-5".to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(pages.pages.len(), 1);
}

#[tokio::test]
async fn mangataro_clock_skew_recovery_and_structured_details() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let chapter_calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = Arc::clone(&chapter_calls);

    let app = Router::new()
        .route("/", get(|| async { "ok" }))
        .route(
            "/wp-json/manga/v1/load",
            post(|| async {
                r#"[
                  {"id":"10","url":"https://mangataro.org/manga/taro-work/","title":"Taro &amp; Co","cover":"https://ex/c.jpg","type":"Manga","description":"Intro","status":"Ongoing"},
                  {"id":"11","url":"https://mangataro.org/manga/taro-novel/","title":"Novel Skip","cover":"","type":"Novel","description":"","status":"Ongoing"}
                ]"#
            }),
        )
        .route(
            "/auth/search",
            post(|| async {
                r#"{"results":[{"id":10,"slug":"taro-work","title":"Taro &amp; Co","thumbnail":"https://ex/c.jpg","type":"Manga","description":"Fast","status":"Completed"}]}"#
            }),
        )
        .route(
            "/wp-json/wp/v2/manga/{id}",
            get(|AxumPath(id): AxumPath<i64>| async move {
                format!(
                    r#"{{
                      "id": {id},
                      "slug": "taro-work",
                      "type": "Manga",
                      "title": {{"rendered": "Taro &amp; Co"}},
                      "content": {{"rendered": "<p>WordPress &amp; prose.</p>"}},
                      "_embedded": {{
                        "wp:featuredmedia": [{{"source_url": "https://ex/front.jpg"}}],
                        "wp:term": [
                          [{{"name": "Fantasy", "taxonomy": "post_tag"}}],
                          [{{"name": "AuthorTaro", "taxonomy": "manga_author"}}]
                        ]
                      }}
                    }}"#
                )
            }),
        )
        .route(
            "/auth/manga-chapters",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                async move {
                    // First attempt simulates clock skew -> 403 with Date header 1 hour ahead.
                    if n == 0 {
                        let server_time = (chrono::Utc::now() + chrono::Duration::hours(1))
                            .to_rfc2822();
                        return (
                            StatusCode::FORBIDDEN,
                            [("Date", server_time)],
                            "clock skew",
                        )
                            .into_response();
                    }
                    let expected_ts = q.get("_ts").and_then(|s| s.parse::<i64>().ok()).unwrap();
                    let expected_dt =
                        chrono::DateTime::from_timestamp(expected_ts, 0).unwrap();
                    let expected_tok = mv_ext_themes::chapter_token(expected_dt, "mng_ch_");
                    assert_eq!(q.get("_t").map(String::as_str), Some(expected_tok.as_str()));

                    (
                        StatusCode::OK,
                        r#"{"chapters":[
                            {"url":"/read/taro-work/ch-5-999","chapter":"5","title":"Arrival","date":"2 hours ago","language":"en","group_name":"ScanOne"},
                            {"url":"/read/taro-work/ch-4-998","chapter":"4","title":null,"date":null,"language":"en","group_name":null},
                            {"url":"/read/taro-work/ch-5-fr","chapter":"5","title":"Skip","date":"2 hours ago","language":"fr","group_name":"N/A"}
                        ],"has_more":false}"#,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/auth/chapter-content",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q.get("chapter_id").map(String::as_str), Some("999"));
                r#"{"images":["/pages/1.png"]}"#
            }),
        )
        .route(
            "/pages/1.png",
            get(|| async {
                let mut png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
                png.extend_from_slice(b"PNGDATA");
                (StatusCode::OK, png)
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ctx = make_ctx(None, HashMap::new());
    let cfg = MangaTaroConfig::new("mangataro", "MangaTaro", &base).unwrap();
    let theme = MangaTaroTheme::new(cfg).unwrap();

    let pop = theme
        .popular_manga(
            &ctx,
            v2::ListingRequest {
                page: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // Novel item skipped
    assert_eq!(pop.mangas.len(), 1);
    assert_eq!(pop.mangas[0].title, "Taro & Co");

    let fast = theme
        .search_manga(
            &ctx,
            v2::SearchRequest {
                page: 1,
                query: "taro".to_owned(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(fast.mangas.len(), 1);
    assert_eq!(fast.mangas[0].status, v2::WorkStatus::Completed as i32);

    let upd = theme
        .manga_update(
            &ctx,
            v2::MangaUpdateRequest {
                manga: Some(v2::MangaRef {
                    stable_key: pop.mangas[0].stable_key.clone(),
                    canonical_url: pop.mangas[0].canonical_url.clone(),
                    upstream_id: pop.mangas[0].upstream_id.clone(),
                    provider_payload: pop.mangas[0].provider_payload.clone(),
                }),
                fetch_details: true,
                fetch_chapters: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(chapter_calls.load(Ordering::SeqCst), 2);
    let d = upd.manga.unwrap();
    assert_eq!(d.synopsis.as_deref(), Some("WordPress & prose."));
    assert!(
        d.credits
            .iter()
            .any(|c| c.role == v2::CreditRole::Author as i32 && c.name == "AuthorTaro")
    );
    assert_eq!(upd.chapters.len(), 2);
    assert_eq!(upd.chapters[0].scanlators, vec!["ScanOne"]);
    assert_eq!(upd.chapters[1].name, "Chapter 4");
    assert!(upd.chapters[1].scanlators.is_empty());
    assert!(upd.chapters[1].published_at_ms.is_none());

    let pages = theme
        .page_list(
            &ctx,
            v2::PageListRequest {
                chapter: Some(v2::ChapterRef {
                    stable_key: upd.chapters[0].stable_key.clone(),
                    canonical_url: upd.chapters[0].canonical_url.clone(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(pages.pages.len(), 1);

    let mut stream = theme
        .get_image(
            &ctx,
            v2::ImageRequest {
                target: Some(v2::image_request::Target::Page(pages.pages[0].clone())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let frame = stream.next().await.unwrap().unwrap();
    assert!(matches!(
        frame.payload.unwrap(),
        v2::image_stream_frame::Payload::Metadata(m) if m.mime == "image/png"
    ));

    let diag = theme
        .run_diagnostics(
            &ctx,
            v2::DiagnosticsRequest {
                source_id: "mangataro".to_owned(),
                depth: v2::DiagnosticDepth::Deep as i32,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(diag.overall_ok);
    assert!(
        diag.checks
            .iter()
            .any(|c| c.name == "page_list" && c.passed)
    );
}

#[tokio::test]
async fn madara_publication_genre_own_text_and_placeholder_filtering() {
    let app = Router::new()
        .route("/", get(|| async { "<html></html>" }))
        .route(
            "/series/",
            get(|| async {
                r#"
                <html><body>
                  <div class="genres">
                    <a href="/publication-genre/action/">Action</a>
                    <a href="/publication-genre/fantasy/">Fantasy</a>
                  </div>
                </body></html>
                "#
            }),
        )
        .route(
            "/series/badge-work/",
            get(|| async {
                r##"
                <html><body>
                  <div class="post-title"><h1><span class="manga-title-badges">HOT</span> Clean Title</h1></div>
                  <div class="author-content"><a href="#">Updating</a><a href="#">Real Author</a></div>
                  <div class="artist-content"><a href="#">Atualizando</a></div>
                  <div class="post-content_item">
                    <h5>Alt Name(s)</h5>
                    <div class="summary-content">Updating; Alt One</div>
                  </div>
                  <ul class="main">
                    <li class="has-child"><a class="has-child" href="#">Full Quality</a>
                      <ul>
                        <li class="has-child"><a class="has-child" href="#">High Quality</a>
                          <ul>
                            <li class="wp-manga-chapter">
                              <a href="/series/badge-work/ch-1/">Chapter 1</a>
                              <span class="chapter-release-date"><span class="timediff">June 1, 2026</span><span class="views">18,656</span></span>
                            </li>
                          </ul>
                        </li>
                      </ul>
                    </li>
                  </ul>
                </body></html>
                "##
            }),
        )
        .route(
            "/series/badge-work/ch-1/",
            get(|| async {
                r#"
                <html><body>
                  <div class="reading-content"><img src="/ads/banner.jpg"></div>
                  <div class="page-break"><img src="/pages/01.jpg"></div>
                </body></html>
                "#
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let ctx = make_ctx(None, HashMap::new());

    let mut cfg = MadaraConfig::new("madara-pd", "Madara PD", &base).unwrap();
    cfg.manga_sub_path = "series".to_owned();
    cfg.genre_directory = "publication-genre".to_owned();
    cfg.dynamic_genres = true;
    cfg.quality_mode = QualityMode::GroupedQualitySections {
        pref_key: "IMG_RES".to_owned(),
    };
    let theme = MadaraTheme::new(cfg).unwrap();

    let filters = theme
        .get_filters(&ctx, v2::FiltersRequest::default())
        .await
        .unwrap();
    let genres = filters.filters.iter().find(|f| f.id == "genres").unwrap();
    assert_eq!(genres.children.len(), 2);

    let upd = theme
        .manga_update(
            &ctx,
            v2::MangaUpdateRequest {
                manga: Some(v2::MangaRef {
                    stable_key: "/series/badge-work/".to_owned(),
                    ..Default::default()
                }),
                fetch_details: true,
                fetch_chapters: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let d = upd.manga.unwrap();
    assert_eq!(d.title, "Clean Title");
    assert_eq!(d.credits.len(), 1);
    assert_eq!(d.credits[0].name, "Real Author");
    assert_eq!(d.alternate_titles.len(), 1);
    assert_eq!(d.alternate_titles[0].title, "Alt One");
    assert_eq!(upd.chapters.len(), 1);
    assert_eq!(upd.chapters[0].quality_label.as_deref(), Some("High"));
    assert!(upd.chapters[0].published_at_ms.is_some());

    let pages = theme
        .page_list(
            &ctx,
            v2::PageListRequest {
                chapter: Some(v2::ChapterRef {
                    stable_key: "/series/badge-work/ch-1/".to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(pages.pages.len(), 1);
    assert!(
        pages.pages[0]
            .image_url
            .as_deref()
            .unwrap()
            .ends_with("/pages/01.jpg")
    );
    assert_eq!(
        pages.pages[0]
            .fetch_headers
            .get("Referer")
            .map(String::as_str),
        Some(format!("{base}/series/badge-work/ch-1/").as_str())
    );
}

#[tokio::test]
async fn mangataro_preserves_status_derives_work_type_and_gates_direct_fetch() {
    let app = Router::new()
        .route("/", get(|| async { "ok" }))
        .route(
            "/wp-json/manga/v1/load",
            post(|| async {
                r#"[{"id":"20","url":"https://mangataro.org/manga/manhwa-work/","title":"Sample","cover":"/c.jpg","type":"Manhwa","description":"Desc","status":"On Hold"}]"#
            }),
        )
        .route(
            "/wp-json/wp/v2/manga/20",
            get(|| async {
                r#"{
                  "id": 20,
                  "slug": "manhwa-work",
                  "type": "manga",
                  "title": {"rendered": "Sample &amp; More"},
                  "content": {"rendered": "<p>Story</p>"},
                  "_embedded": {
                    "wp:featuredmedia": [{"source_url": "/c.jpg"}],
                    "wp:term": [
                      [{"name": "Manhwa", "taxonomy": "post_tag"}, {"name": "Boys&#8217; Love", "taxonomy": "post_tag"}]
                    ]
                  }
                }"#
            }),
        )
        .route(
            "/auth/manga-chapters",
            get(|| async { r#"{"chapters":[],"has_more":false}"# }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ctx = make_ctx(None, HashMap::new());
    let mut cfg = MangaTaroConfig::new("mangataro", "MangaTaro", &base).unwrap();
    cfg.http = cfg.http.antibot(true);
    let theme = MangaTaroTheme::new(cfg).unwrap();

    let info = theme.info();
    assert!(!info.is_configurable);
    assert!(
        !info
            .capabilities
            .contains(&(v2::Capability::DirectImageFetch as i32))
    );
    assert!(
        info.static_filters
            .iter()
            .any(|f| f.id == "search_with_filters")
    );

    let search = theme
        .search_manga(
            &ctx,
            v2::SearchRequest {
                page: 1,
                query: "sample".to_owned(),
                filters: vec![
                    v2::FilterChange {
                        id: "search_with_filters".to_owned(),
                        state: Some(v2::filter_change::State::Checked(true)),
                        ..Default::default()
                    },
                    v2::FilterChange {
                        id: "sort".to_owned(),
                        state: Some(v2::filter_change::State::Sort(v2::SortSelection {
                            index: 1,
                            ascending: false,
                        })),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(search.mangas[0].status, v2::WorkStatus::OnHiatus as i32);

    let upd = theme
        .manga_update(
            &ctx,
            v2::MangaUpdateRequest {
                manga: Some(v2::MangaRef {
                    stable_key: search.mangas[0].stable_key.clone(),
                    canonical_url: search.mangas[0].canonical_url.clone(),
                    upstream_id: search.mangas[0].upstream_id.clone(),
                    provider_payload: search.mangas[0].provider_payload.clone(),
                }),
                fetch_details: true,
                fetch_chapters: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let d = upd.manga.unwrap();
    assert_eq!(d.status, v2::WorkStatus::OnHiatus as i32);
    assert_eq!(d.work_type, v2::WorkType::Manhwa as i32);
    assert!(d.terms.iter().any(|t| t.name == "Boys’ Love"));

    // Deep diagnostics should fail when manga_update returns an error (here empty chapters -> passed=false).
    let diag = theme
        .run_diagnostics(
            &ctx,
            v2::DiagnosticsRequest {
                source_id: "mangataro".to_owned(),
                depth: v2::DiagnosticDepth::Deep as i32,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!diag.overall_ok);
}
