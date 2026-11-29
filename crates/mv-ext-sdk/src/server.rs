//! Worker-side gRPC server over a Unix domain socket with panic containment and redaction.

use crate::context::RequestCtx;
use crate::env::WorkerEnv;
use crate::error::SdkError;
use crate::host_services::{HostServicesSlot, validate_uds_path};
use crate::image::ImageBoxStream;
use crate::prefs::Preferences;
use crate::redact::Redactor;
use crate::source::{ExtensionRuntime, SourceEntry};
use futures::FutureExt;
use mv_ext_proto::{MAX_GRPC_MESSAGE_BYTES, v2};
use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;
use tokio::net::UnixListener;
use tokio_stream::wrappers::UnixListenerStream;
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};
use tracing::error;

struct ActiveRpcGuard<'a>(&'a AtomicU32);

impl<'a> ActiveRpcGuard<'a> {
    fn new(counter: &'a AtomicU32) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for ActiveRpcGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

trait HasMeta {
    fn meta_mut(&mut self) -> &mut Option<v2::ResponseMeta>;
}

macro_rules! has_meta {
    ($($t:ty),+) => {
        $(impl HasMeta for $t {
            fn meta_mut(&mut self) -> &mut Option<v2::ResponseMeta> {
                &mut self.meta
            }
        })+
    };
}

has_meta!(
    v2::ListingResponse,
    v2::MangaUpdateResponse,
    v2::PageListResponse,
    v2::FiltersResponse,
    v2::UrlResponse,
    v2::IdentityCheckResponse
);

/// Merges request-context warnings/counters into the response's own `ResponseMeta`.
fn finish<T: HasMeta>(mut resp: T, ctx: &RequestCtx) -> T {
    let ctx_meta = ctx.build_response_meta();
    let slot = resp.meta_mut();
    let mut merged = match slot.take() {
        Some(mut m) => {
            m.warnings.extend(ctx_meta.warnings);
            m.present_optional_fields
                .extend(ctx_meta.present_optional_fields);
            m.upstream_requests += ctx_meta.upstream_requests;
            m.upstream_bytes += ctx_meta.upstream_bytes;
            m
        }
        None => ctx_meta,
    };
    ctx.redactor().redact_response_meta(&mut merged);
    *slot = Some(merged);
    resp
}

fn panic_payload_str(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(non-string panic payload)")
}

struct WorkerServer {
    runtime: Arc<ExtensionRuntime>,
    env: Arc<WorkerEnv>,
    host_services: Arc<HostServicesSlot>,
    started_at: Instant,
    active_rpcs: Arc<AtomicU32>,
    shutdown: CancellationToken,
}

impl WorkerServer {
    fn begin(
        &self,
        source_id: &str,
        prefs: &HashMap<String, v2::PreferenceValue>,
    ) -> Result<(&SourceEntry, RequestCtx), Status> {
        let entry = self
            .runtime
            .sources
            .get(source_id)
            .ok_or_else(|| Status::not_found(format!("unknown source '{source_id}'")))?;
        let prefs = Preferences::new(prefs.clone(), entry.secret_keys.clone());
        let redactor = Redactor::new(prefs.extract_secret_values());
        let ctx = RequestCtx::new(
            source_id.to_owned(),
            Arc::clone(&self.env),
            prefs,
            redactor,
            Arc::clone(&self.host_services),
        );
        Ok((entry, ctx))
    }

    /// Runs a handler with active-RPC accounting, `catch_unwind`, and error redaction.
    async fn guarded<T, F>(&self, ctx: &RequestCtx, op: &str, fut: F) -> Result<T, Status>
    where
        F: Future<Output = Result<T, SdkError>>,
    {
        let _active = ActiveRpcGuard::new(&self.active_rpcs);
        match AssertUnwindSafe(fut).catch_unwind().await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(err)) => Err(err.into_status(ctx.redactor(), ctx.source_id())),
            Err(payload) => {
                let scrubbed = ctx
                    .redactor()
                    .redact_text(panic_payload_str(payload.as_ref()));
                error!(source_id = %ctx.source_id(), rpc = op, panic = %scrubbed, "extension RPC panicked");
                Err(SdkError::Diagnostic(Box::new(
                    ctx.error(
                        v2::IssueKind::ExtensionBug,
                        "worker_panic",
                        format!("Extension worker panicked in {op}: {scrubbed}"),
                    )
                    .remediation("Restart extension or inspect worker stderr")
                    .context("rpc", op)
                    .build(),
                ))
                .into_status(ctx.redactor(), ctx.source_id()))
            }
        }
    }
}

macro_rules! unary {
    ($self:ident, $request:ident, $op:literal, $method:ident) => {{
        let req = $request.into_inner();
        let (entry, ctx) = $self.begin(&req.source_id, &req.preferences)?;
        let resp = $self
            .guarded(&ctx, $op, entry.source.$method(&ctx, req))
            .await?;
        Ok(Response::new(finish(resp, &ctx)))
    }};
}

macro_rules! unary_no_prefs {
    ($self:ident, $request:ident, $op:literal, $method:ident) => {{
        let req = $request.into_inner();
        let (entry, ctx) = $self.begin(&req.source_id, &HashMap::new())?;
        let resp = $self
            .guarded(&ctx, $op, entry.source.$method(&ctx, req))
            .await?;
        Ok(Response::new(finish(resp, &ctx)))
    }};
}

#[tonic::async_trait]
impl v2::source_extension_server::SourceExtension for WorkerServer {
    type GetImageStream = ImageBoxStream;

    async fn get_manifest(
        &self,
        _request: Request<v2::Empty>,
    ) -> Result<Response<v2::ExtensionManifest>, Status> {
        Ok(Response::new(self.runtime.manifest()))
    }

    async fn health(
        &self,
        _request: Request<v2::Empty>,
    ) -> Result<Response<v2::WorkerHealth>, Status> {
        Ok(Response::new(v2::WorkerHealth {
            ready: true,
            uptime_ms: self.started_at.elapsed().as_millis() as u64,
            active_rpcs: self.active_rpcs.load(Ordering::Relaxed),
            version: self.runtime.info.version.clone(),
        }))
    }

    async fn run_diagnostics(
        &self,
        request: Request<v2::DiagnosticsRequest>,
    ) -> Result<Response<v2::DiagnosticsReport>, Status> {
        let req = request.into_inner();
        let (entry, ctx) = self.begin(&req.source_id, &req.preferences)?;
        let mut report = self
            .guarded(
                &ctx,
                "RunDiagnostics",
                entry.source.run_diagnostics(&ctx, req),
            )
            .await?;
        for check in &mut report.checks {
            check.name = ctx.redactor().redact_text(&check.name);
            check.summary = ctx.redactor().redact_text(&check.summary);
            if let Some(error) = &mut check.error {
                ctx.redactor().redact_diagnostic_error(error);
            }
        }
        Ok(Response::new(report))
    }

    async fn shutdown(
        &self,
        request: Request<v2::ShutdownRequest>,
    ) -> Result<Response<v2::Empty>, Status> {
        let req = request.into_inner();
        for id in &self.runtime.order {
            self.runtime.sources[id].source.on_shutdown(&req).await;
        }
        self.shutdown.cancel();
        Ok(Response::new(v2::Empty {}))
    }

    async fn get_filters(
        &self,
        request: Request<v2::FiltersRequest>,
    ) -> Result<Response<v2::FiltersResponse>, Status> {
        unary!(self, request, "GetFilters", get_filters)
    }

    async fn popular_manga(
        &self,
        request: Request<v2::ListingRequest>,
    ) -> Result<Response<v2::ListingResponse>, Status> {
        unary!(self, request, "PopularManga", popular_manga)
    }

    async fn latest_updates(
        &self,
        request: Request<v2::ListingRequest>,
    ) -> Result<Response<v2::ListingResponse>, Status> {
        unary!(self, request, "LatestUpdates", latest_updates)
    }

    async fn search_manga(
        &self,
        request: Request<v2::SearchRequest>,
    ) -> Result<Response<v2::ListingResponse>, Status> {
        unary!(self, request, "SearchManga", search_manga)
    }

    async fn manga_update(
        &self,
        request: Request<v2::MangaUpdateRequest>,
    ) -> Result<Response<v2::MangaUpdateResponse>, Status> {
        unary!(self, request, "MangaUpdate", manga_update)
    }

    async fn page_list(
        &self,
        request: Request<v2::PageListRequest>,
    ) -> Result<Response<v2::PageListResponse>, Status> {
        unary!(self, request, "PageList", page_list)
    }

    async fn resolve_image_url(
        &self,
        request: Request<v2::ResolveImageUrlRequest>,
    ) -> Result<Response<v2::UrlResponse>, Status> {
        unary!(self, request, "ResolveImageUrl", resolve_image_url)
    }

    async fn get_image(
        &self,
        request: Request<v2::ImageRequest>,
    ) -> Result<Response<Self::GetImageStream>, Status> {
        let req = request.into_inner();
        let (entry, ctx) = self.begin(&req.source_id, &req.preferences)?;
        let stream = self
            .guarded(&ctx, "GetImage", entry.source.get_image(&ctx, req))
            .await?;
        Ok(Response::new(stream))
    }

    async fn resolve_identity(
        &self,
        request: Request<v2::IdentityCheckRequest>,
    ) -> Result<Response<v2::IdentityCheckResponse>, Status> {
        unary!(self, request, "ResolveIdentity", resolve_identity)
    }

    async fn manga_url(
        &self,
        request: Request<v2::MangaRefRequest>,
    ) -> Result<Response<v2::UrlResponse>, Status> {
        unary_no_prefs!(self, request, "MangaUrl", manga_url)
    }

    async fn chapter_url(
        &self,
        request: Request<v2::ChapterRefRequest>,
    ) -> Result<Response<v2::UrlResponse>, Status> {
        unary_no_prefs!(self, request, "ChapterUrl", chapter_url)
    }
}

/// Serves the extension over `sock_path` (`chmod 0600`) until `shutdown` is cancelled.
pub async fn serve_uds(
    runtime: Arc<ExtensionRuntime>,
    sock_path: PathBuf,
    env: Arc<WorkerEnv>,
    shutdown: CancellationToken,
) -> Result<(), std::io::Error> {
    validate_uds_path(&sock_path)?;
    if let Some(parent) = sock_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    match tokio::fs::remove_file(&sock_path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    let listener = UnixListener::bind(&sock_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600)).await?;
    }

    let svc = WorkerServer {
        runtime,
        host_services: Arc::new(HostServicesSlot::new(env.host_sock.clone())),
        env,
        started_at: Instant::now(),
        active_rpcs: Arc::new(AtomicU32::new(0)),
        shutdown: shutdown.clone(),
    };

    let res = tonic::transport::Server::builder()
        .add_service(
            v2::source_extension_server::SourceExtensionServer::new(svc)
                .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
                .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES),
        )
        .serve_with_incoming_shutdown(UnixListenerStream::new(listener), shutdown.cancelled())
        .await;

    let _ = tokio::fs::remove_file(&sock_path).await;
    res.map_err(std::io::Error::other)
}

/// Standard worker entry point: logs to stderr, reads the host environment, handles
/// `SIGTERM`/`SIGINT`, and serves on `MANGAVAULT_WORKER_SOCK`.
pub async fn run(runtime: ExtensionRuntime) -> Result<(), Box<dyn std::error::Error>> {
    // The default hook prints the raw payload before the runner can redact it.
    std::panic::set_hook(Box::new(|panic| {
        if let Some(location) = panic.location() {
            eprintln!("Extension worker panicked at {location}");
        }
    }));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let env = Arc::new(WorkerEnv::from_env());
    let sock = env.require_worker_sock()?;
    let shutdown = CancellationToken::new();

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) {
            let token = shutdown.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = int.recv() => {}
                }
                token.cancel();
            });
        }
    }

    serve_uds(Arc::new(runtime), sock, env, shutdown).await?;
    Ok(())
}
