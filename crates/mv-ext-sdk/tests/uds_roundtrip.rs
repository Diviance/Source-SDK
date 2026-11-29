use futures::StreamExt;
use mv_ext_sdk::v2;
use mv_ext_sdk::{
    ExposeSecret, ExtensionBuilder, ExtensionRuntime, HostServicesClient, RequestCtx, SdkResult,
    Source, WorkerEnv, async_trait, pref_password, serve_uds, stream_image_bytes, string_value,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};
use tokio_stream::wrappers::UnixListenerStream;
use tokio_util::sync::CancellationToken;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Request, Response, Status};
use tower::service_fn;

const SECRET: &str = "hunter2_pw";

struct TestSource;

fn pw(ctx: &RequestCtx) -> String {
    ctx.prefs()
        .get_secret("pw")
        .map(|s| s.expose_secret().to_owned())
        .unwrap_or_default()
}

#[async_trait]
impl Source for TestSource {
    fn info(&self) -> v2::SourceInfo {
        v2::SourceInfo {
            id: "t".to_owned(),
            name: "t".to_owned(),
            preferences: vec![pref_password("pw", "Password", "")],
            capabilities: vec![v2::Capability::Popular as i32],
            ..Default::default()
        }
    }

    async fn popular_manga(
        &self,
        ctx: &RequestCtx,
        _req: v2::ListingRequest,
    ) -> SdkResult<v2::ListingResponse> {
        ctx.warn(
            "optional_selector_miss",
            "manga.synopsis",
            &format!("miss for {} ?token=abc", pw(ctx)),
        );
        ctx.record_upstream(1, 10);
        Ok(v2::ListingResponse {
            mangas: vec![v2::MangaDetails {
                stable_key: "k".to_owned(),
                title: "Popular".to_owned(),
                ..Default::default()
            }],
            meta: Some(v2::ResponseMeta {
                upstream_requests: 1,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    async fn search_manga(
        &self,
        ctx: &RequestCtx,
        req: v2::SearchRequest,
    ) -> SdkResult<v2::ListingResponse> {
        let secret = pw(ctx);
        match req.query.as_str() {
            "__panic__" => panic!("boom {secret} token=zzz1"),
            "__secret_err__" => Err(ctx
                .error(
                    v2::IssueKind::SiteLayoutChanged,
                    "selector_miss",
                    format!("failed {secret} at https://x.invalid/?token=tok9"),
                )
                .context("cookie", "a=b")
                .context("url", "https://x.invalid/?api_key=k7&p=1")
                .into_err()),
            "__antibot__" => {
                let client = ctx
                    .host_services()
                    .await?
                    .ok_or_else(|| mv_ext_sdk::SdkError::Transport("no host".into()))?;
                let solved = client
                    .solve_antibot(v2::AntiBotSolveRequest {
                        extension_id: "ext".to_owned(),
                        source_id: "t".to_owned(),
                        url: "https://x.invalid/c".to_owned(),
                        method: "GET".to_owned(),
                        ..Default::default()
                    })
                    .await?;
                Ok(v2::ListingResponse {
                    mangas: vec![v2::MangaDetails {
                        title: solved.body,
                        ..Default::default()
                    }],
                    ..Default::default()
                })
            }
            "__diag_event__" => {
                let client = ctx
                    .host_services()
                    .await?
                    .ok_or_else(|| mv_ext_sdk::SdkError::Transport("no host".into()))?;
                client
                    .report_diagnostic_event(
                        v2::DiagnosticEvent {
                            extension_id: "ext".to_owned(),
                            source_id: "t".to_owned(),
                            error: Some(v2::DiagnosticError {
                                summary: format!("leak {secret} ?token=ev1"),
                                debug_context: HashMap::from([(
                                    "cookie".to_owned(),
                                    "bad=1".to_owned(),
                                )]),
                                ..Default::default()
                            }),
                            occurred_at_ms: 1,
                        },
                        ctx.redactor(),
                    )
                    .await?;
                Ok(v2::ListingResponse::default())
            }
            _ => Ok(v2::ListingResponse::default()),
        }
    }

    async fn get_image(
        &self,
        _ctx: &RequestCtx,
        _req: v2::ImageRequest,
    ) -> SdkResult<mv_ext_sdk::ImageBoxStream> {
        Ok(stream_image_bytes(
            v2::ImageMetadata {
                mime: "image/jpeg".to_owned(),
                content_length: 600 * 1024,
                headers: HashMap::new(),
            },
            vec![9u8; 600 * 1024],
        ))
    }
}

fn runtime() -> ExtensionRuntime {
    ExtensionBuilder::new(v2::ExtensionInfo {
        id: "ext".to_owned(),
        name: "Ext".to_owned(),
        version: "1.0.0".to_owned(),
        ..Default::default()
    })
    .source(TestSource)
    .build()
    .unwrap()
}

async fn connect(sock: &Path) -> v2::source_extension_client::SourceExtensionClient<Channel> {
    for _ in 0..200 {
        if sock.exists() {
            let p = sock.to_path_buf();
            if let Ok(chan) = Endpoint::try_from("http://[::]:50051")
                .unwrap()
                .connect_with_connector(service_fn(move |_: Uri| {
                    let p = p.clone();
                    async move {
                        Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(
                            UnixStream::connect(p).await?,
                        ))
                    }
                }))
                .await
            {
                return v2::source_extension_client::SourceExtensionClient::new(chan);
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("worker socket never came up");
}

struct Worker {
    _dir: tempfile::TempDir,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
    client: v2::source_extension_client::SourceExtensionClient<Channel>,
}

async fn start(host_sock: Option<PathBuf>) -> Worker {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("w.sock");
    let cancel = CancellationToken::new();
    let env = Arc::new(WorkerEnv {
        host_sock,
        worker_sock: Some(sock.clone()),
        ..Default::default()
    });
    let task = tokio::spawn(serve_uds(
        Arc::new(runtime()),
        sock.clone(),
        env,
        cancel.clone(),
    ));
    let client = connect(&sock).await;
    Worker {
        _dir: dir,
        cancel,
        task,
        client,
    }
}

fn prefs() -> HashMap<String, v2::PreferenceValue> {
    HashMap::from([("pw".to_owned(), string_value(SECRET))])
}

fn search(query: &str) -> v2::SearchRequest {
    v2::SearchRequest {
        source_id: "t".to_owned(),
        page: 1,
        query: query.to_owned(),
        preferences: prefs(),
        ..Default::default()
    }
}

#[tokio::test]
async fn manifest_health_meta_merge_and_unknown_routes() {
    let mut w = start(None).await;

    let manifest = w
        .client
        .get_manifest(v2::Empty {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(manifest.protocol_version, 2);
    assert_eq!(manifest.sources[0].id, "t");
    assert!(manifest.sources[0].preferences[0].secret);

    let health = w.client.health(v2::Empty {}).await.unwrap().into_inner();
    assert!(health.ready);
    assert_eq!(health.version, "1.0.0");

    let resp = w
        .client
        .popular_manga(v2::ListingRequest {
            source_id: "t".to_owned(),
            page: 1,
            preferences: prefs(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    let meta = resp.meta.unwrap();
    assert_eq!(meta.upstream_requests, 2, "handler meta + ctx meta merged");
    assert_eq!(meta.upstream_bytes, 10);
    let msg = &meta.warnings[0].message;
    assert!(
        !msg.contains(SECRET) && !msg.contains("abc"),
        "leaked: {msg}"
    );

    let err = w
        .client
        .popular_manga(v2::ListingRequest {
            source_id: "nope".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::NotFound);

    let err = w
        .client
        .get_filters(v2::FiltersRequest {
            source_id: "t".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unimplemented);

    w.client
        .shutdown(v2::ShutdownRequest {
            grace_ms: 10,
            reason: "test".to_owned(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), w.task)
        .await
        .expect("server stops after Shutdown")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn get_image_streams_multiple_chunks() {
    let mut w = start(None).await;
    let mut stream = w
        .client
        .get_image(v2::ImageRequest {
            source_id: "t".to_owned(),
            preferences: HashMap::new(),
            target: None,
        })
        .await
        .unwrap()
        .into_inner();
    let (mut meta, mut frames, mut total) = (None, 0, 0usize);
    while let Some(frame) = stream.next().await {
        match frame.unwrap().payload.unwrap() {
            v2::image_stream_frame::Payload::Metadata(m) => meta = Some(m),
            v2::image_stream_frame::Payload::Data(d) => {
                frames += 1;
                total += d.len();
            }
        }
    }
    assert_eq!(meta.unwrap().mime, "image/jpeg");
    assert_eq!(total, 600 * 1024);
    assert!(frames >= 3, "expected multi-chunk stream, got {frames}");
    w.cancel.cancel();
}

#[tokio::test]
async fn panic_is_contained_and_secret_never_leaks() {
    let mut w = start(None).await;

    let err = w
        .client
        .search_manga(search("__panic__"))
        .await
        .unwrap_err();
    let diag = mv_ext_sdk::proto::diagnostic_from_status(&err).expect("DiagnosticError");
    assert_eq!(diag.kind, v2::IssueKind::ExtensionBug as i32);
    assert_eq!(diag.code, "worker_panic");
    assert_eq!(diag.source_id, "t");
    assert!(!diag.summary.contains(SECRET), "{}", diag.summary);
    assert!(!diag.summary.contains("zzz1"), "{}", diag.summary);
    assert!(!err.message().contains(SECRET));

    // Worker keeps serving after the panic.
    let ok = w.client.search_manga(search("fine")).await.unwrap();
    assert!(ok.into_inner().mangas.is_empty());
    let health = w.client.health(v2::Empty {}).await.unwrap().into_inner();
    assert_eq!(health.active_rpcs, 0);
    w.cancel.cancel();
}

#[tokio::test]
async fn diagnostic_errors_are_redacted() {
    let mut w = start(None).await;
    let err = w
        .client
        .search_manga(search("__secret_err__"))
        .await
        .unwrap_err();
    let diag = mv_ext_sdk::proto::diagnostic_from_status(&err).unwrap();
    assert_eq!(diag.kind, v2::IssueKind::SiteLayoutChanged as i32);
    assert!(!diag.summary.contains(SECRET) && !diag.summary.contains("tok9"));
    assert!(!diag.debug_context.contains_key("cookie"));
    let url = &diag.debug_context["url"];
    assert!(!url.contains("k7") && url.contains("p=1"), "{url}");
    w.cancel.cancel();
}

#[derive(Default, Clone)]
struct MockHost {
    events: Arc<Mutex<Vec<v2::DiagnosticEvent>>>,
}

#[tonic::async_trait]
impl v2::host_services_server::HostServices for MockHost {
    async fn solve_anti_bot(
        &self,
        request: Request<v2::AntiBotSolveRequest>,
    ) -> Result<Response<v2::AntiBotSolveResponse>, Status> {
        let r = request.into_inner();
        Ok(Response::new(v2::AntiBotSolveResponse {
            status: 200,
            final_url: r.url,
            body: "solved".to_owned(),
            ..Default::default()
        }))
    }

    async fn report_diagnostic_event(
        &self,
        request: Request<v2::DiagnosticEvent>,
    ) -> Result<Response<v2::Empty>, Status> {
        self.events.lock().unwrap().push(request.into_inner());
        Ok(Response::new(v2::Empty {}))
    }
}

#[tokio::test]
async fn reverse_host_services_roundtrip_with_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let host_sock = dir.path().join("h.sock");
    let host = MockHost::default();
    let listener = UnixListener::bind(&host_sock).unwrap();
    let svc = v2::host_services_server::HostServicesServer::new(host.clone());
    let host_task = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(svc)
            .serve_with_incoming(UnixListenerStream::new(listener)),
    );

    let mut w = start(Some(host_sock.clone())).await;

    let r = w.client.search_manga(search("__antibot__")).await.unwrap();
    assert_eq!(r.into_inner().mangas[0].title, "solved");

    w.client
        .search_manga(search("__diag_event__"))
        .await
        .unwrap();
    let events = host.events.lock().unwrap().clone();
    assert_eq!(events.len(), 1);
    let err = events[0].error.as_ref().unwrap();
    assert!(!err.summary.contains(SECRET) && !err.summary.contains("ev1"));
    assert!(!err.debug_context.contains_key("cookie"));

    // Direct client connect works too.
    let direct = HostServicesClient::connect_uds(&host_sock).await.unwrap();
    let solved = direct
        .solve_antibot(v2::AntiBotSolveRequest::default())
        .await
        .unwrap();
    assert_eq!(solved.status, 200);

    w.cancel.cancel();
    host_task.abort();
}
