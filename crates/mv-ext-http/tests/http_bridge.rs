//! Integration tests for `mv-ext-http` using an in-process `axum` server and mock
//! reverse `HostServices` UDS server.

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use futures::StreamExt;
use mv_ext_http::{HttpConfig, MvHttpClient, RateLimitConfig};
use mv_ext_sdk::{
    HostServicesSlot, Preferences, Redactor, RequestCtx, SdkError, SecretString, WorkerEnv, v2,
};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tempfile::tempdir;
use tokio::net::{TcpListener, UnixListener};
use tokio_stream::wrappers::UnixListenerStream;
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};

#[derive(Clone, Default)]
struct AppState {
    solve_count: Arc<AtomicUsize>,
    direct_count: Arc<AtomicUsize>,
}

async fn spawn_http_server(state: AppState) -> SocketAddr {
    let app = Router::new()
        .route("/ok", get(|| async { "hello world" }))
        .route(
            "/protected",
            get(|State(s): State<AppState>, headers: HeaderMap| async move {
                s.direct_count.fetch_add(1, Ordering::SeqCst);
                let has_clearance = headers
                    .get("cookie")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|c| c.contains("cf_clearance=valid"));
                let has_ua = headers
                    .get("user-agent")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|u| u.contains("SolvedBrowser"));
                if has_clearance && has_ua {
                    (StatusCode::OK, "unlocked-direct").into_response()
                } else {
                    (
                        StatusCode::FORBIDDEN,
                        [("CF-Mitigated", "challenge"), ("Content-Type", "text/html")],
                        "<title>Just a moment...</title>",
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/img.bin",
            get(|headers: HeaderMap| async move {
                let has_clearance = headers
                    .get("cookie")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|c| c.contains("cf_clearance=valid"));
                if !has_clearance {
                    return (
                        StatusCode::FORBIDDEN,
                        [("CF-Mitigated", "challenge"), ("Content-Type", "text/html")],
                        b"<title>Just a moment...</title>".to_vec(),
                    )
                        .into_response();
                }
                let mut h = HeaderMap::new();
                h.insert(
                    "content-type",
                    HeaderValue::from_static("application/octet-stream"),
                );
                let mut payload = vec![0xFF, 0xD8, 0xFF, 0xE0];
                payload.extend_from_slice(b"FAKEJPEGDATA");
                (StatusCode::OK, h, payload).into_response()
            }),
        )
        .route(
            "/rate-limited",
            get(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("Retry-After", "7")],
                    "slow down",
                )
            }),
        )
        .route(
            "/missing",
            get(|| async { (StatusCode::NOT_FOUND, "gone") }),
        )
        .route(
            "/auth-fail",
            get(|| async { (StatusCode::UNAUTHORIZED, "login") }),
        )
        .route(
            "/bad-gateway",
            get(|| async { (StatusCode::BAD_GATEWAY, "oops") }),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

struct MockHostServices {
    solves: Arc<AtomicUsize>,
    base_url: String,
}

#[tonic::async_trait]
impl v2::host_services_server::HostServices for MockHostServices {
    async fn solve_anti_bot(
        &self,
        _request: Request<v2::AntiBotSolveRequest>,
    ) -> Result<Response<v2::AntiBotSolveResponse>, Status> {
        self.solves.fetch_add(1, Ordering::SeqCst);
        Ok(Response::new(v2::AntiBotSolveResponse {
            status: 200,
            final_url: format!("{}/protected", self.base_url),
            body: "unlocked-from-solver".to_owned(),
            cookies: HashMap::from([("cf_clearance".to_owned(), "valid".to_owned())]),
            headers: HashMap::new(),
            user_agent: "SolvedBrowser/1.0".to_owned(),
        }))
    }

    async fn report_diagnostic_event(
        &self,
        _request: Request<v2::DiagnosticEvent>,
    ) -> Result<Response<v2::Empty>, Status> {
        Ok(Response::new(v2::Empty {}))
    }
}

async fn start_mock_host_services(
    sock: &Path,
    solves: Arc<AtomicUsize>,
    base_url: String,
) -> CancellationToken {
    let listener = UnixListener::bind(sock).unwrap();
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let svc = MockHostServices { solves, base_url };
    tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(v2::host_services_server::HostServicesServer::new(svc))
            .serve_with_incoming_shutdown(UnixListenerStream::new(listener), token.cancelled())
            .await;
    });
    cancel
}

fn make_ctx(host_sock: Option<std::path::PathBuf>) -> RequestCtx {
    let env = WorkerEnv {
        extension_id: Some("test-ext".to_owned()),
        host_sock: host_sock.clone(),
        ..Default::default()
    };
    RequestCtx::new(
        "test-src".to_owned(),
        Arc::new(env),
        Preferences::new(HashMap::new(), HashSet::new()),
        Redactor::new([SecretString::from("my_secret_pw".to_owned())]),
        Arc::new(HostServicesSlot::new(host_sock)),
    )
}

#[tokio::test]
async fn classifies_http_statuses_and_redacts_query_tokens() {
    let addr = spawn_http_server(AppState::default()).await;
    let base = format!("http://{addr}");
    let client = MvHttpClient::new(HttpConfig::new(&base).unwrap().max_retries(0)).unwrap();
    let ctx = make_ctx(None);

    let err_429 = client
        .get(&ctx, "/rate-limited?token=secret123")
        .await
        .unwrap_err();
    match err_429 {
        SdkError::Diagnostic(d) => {
            assert_eq!(d.kind, v2::IssueKind::RateLimited as i32);
            assert_eq!(d.retry_after_ms, 7000);
            assert!(d.retryable);
            assert!(!d.debug_context["url_path"].contains("secret123"));
        }
        other => panic!("unexpected: {other:?}"),
    }

    let err_404 = client.get(&ctx, "/missing").await.unwrap_err();
    assert!(matches!(
        err_404,
        SdkError::Diagnostic(d) if d.kind == v2::IssueKind::ContentUnavailable as i32
    ));

    let err_401 = client.get(&ctx, "/auth-fail").await.unwrap_err();
    assert!(matches!(
        err_401,
        SdkError::Diagnostic(d) if d.kind == v2::IssueKind::AuthExpired as i32
    ));

    let err_502 = client.get(&ctx, "/bad-gateway").await.unwrap_err();
    assert!(matches!(
        err_502,
        SdkError::Diagnostic(d) if d.kind == v2::IssueKind::UpstreamServerError as i32
    ));
}

#[tokio::test]
async fn solves_antibot_persists_session_coalesces_concurrent_and_streams_sniffed_image() {
    let dir = tempdir().unwrap();
    let state = AppState::default();
    let addr = spawn_http_server(state.clone()).await;
    let base = format!("http://{addr}");

    let sock = dir.path().join("host.sock");
    let cancel = start_mock_host_services(&sock, state.solve_count.clone(), base.clone()).await;

    let state_file = dir.path().join("antibot.json");
    let cfg = HttpConfig::new(&base)
        .unwrap()
        .antibot(true)
        .state_file(&state_file);
    let client = Arc::new(MvHttpClient::new(cfg.clone()).unwrap());
    let ctx = Arc::new(make_ctx(Some(sock.clone())));

    // Concurrent challenged GETs must coalesce to 1 HostServices SolveAntiBot call.
    let c1 = Arc::clone(&client);
    let c2 = Arc::clone(&client);
    let x1 = Arc::clone(&ctx);
    let x2 = Arc::clone(&ctx);
    let (r1, r2) = tokio::join!(async move { c1.get(&x1, "/protected").await }, async move {
        c2.get(&x2, "/protected").await
    });
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    assert!(r1.is_success() && r2.is_success());
    assert_eq!(state.solve_count.load(Ordering::SeqCst), 1);

    // Subsequent call uses persisted cookies+UA and succeeds directly with 0 new solves.
    let r3 = client.get(&ctx, "/protected").await.unwrap();
    assert_eq!(r3.text(), "unlocked-direct");
    assert_eq!(state.solve_count.load(Ordering::SeqCst), 1);

    // A fresh client loading from the same state file also succeeds without solving!
    let client2 = MvHttpClient::new(cfg).unwrap();
    let r4 = client2.get(&ctx, "/protected").await.unwrap();
    assert_eq!(r4.text(), "unlocked-direct");
    assert_eq!(state.solve_count.load(Ordering::SeqCst), 1);

    // Challenged image uses bootstrap solve + direct binary fetch + magic-byte MIME sniffing.
    let img_client = MvHttpClient::new(
        HttpConfig::new(&base)
            .unwrap()
            .antibot(true)
            .antibot_bootstrap_url(&format!("{base}/protected")),
    )
    .unwrap();
    let mut stream = img_client
        .fetch_image_stream(&ctx, "/img.bin", Some("/protected"), &[])
        .await
        .unwrap();
    let first = stream.next().await.unwrap().unwrap();
    match first.payload.unwrap() {
        v2::image_stream_frame::Payload::Metadata(m) => {
            assert_eq!(m.mime, "image/jpeg");
        }
        other => panic!("expected metadata frame, got {other:?}"),
    }
    let second = stream.next().await.unwrap().unwrap();
    match second.payload.unwrap() {
        v2::image_stream_frame::Payload::Data(bytes) => {
            assert!(bytes.ends_with(b"FAKEJPEGDATA"));
        }
        other => panic!("expected data frame, got {other:?}"),
    }

    cancel.cancel();
}

#[tokio::test]
async fn challenged_without_host_services_reports_dependency_missing() {
    let addr = spawn_http_server(AppState::default()).await;
    let base = format!("http://{addr}");
    let client = MvHttpClient::new(HttpConfig::new(&base).unwrap().antibot(true)).unwrap();
    let ctx = make_ctx(None);

    let err = client.get(&ctx, "/protected").await.unwrap_err();
    match err {
        SdkError::Diagnostic(d) => {
            assert_eq!(d.kind, v2::IssueKind::DependencyMissing as i32);
            assert_eq!(d.code, "antibot_host_unavailable");
        }
        other => panic!("expected DependencyMissing, got {other:?}"),
    }
}

#[tokio::test]
async fn rate_limiter_paces_requests() {
    let addr = spawn_http_server(AppState::default()).await;
    let base = format!("http://{addr}");
    let rl = RateLimitConfig::per_period(Duration::from_millis(80), NonZeroU32::new(1).unwrap());
    let client = MvHttpClient::new(HttpConfig::new(&base).unwrap().rate_limit(rl)).unwrap();
    let ctx = make_ctx(None);

    let start = Instant::now();
    for _ in 0..3 {
        let r = client.get(&ctx, "/ok").await.unwrap();
        assert_eq!(r.text(), "hello world");
    }
    assert!(start.elapsed() >= Duration::from_millis(120));
}
