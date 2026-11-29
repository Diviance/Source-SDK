//! Reverse `HostServices` client (worker → host) over UDS.

use crate::error::{SdkError, SdkResult};
use crate::redact::Redactor;
use mv_ext_proto::v2;
use std::path::{Path, PathBuf};
use tokio::net::UnixStream;
use tokio::sync::OnceCell;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

/// Linux `sockaddr_un.sun_path` budget we allow before failing fast.
pub const MAX_UDS_PATH_BYTES: usize = 104;

pub fn validate_uds_path(path: &Path) -> Result<(), std::io::Error> {
    let len = path.as_os_str().len();
    if len >= MAX_UDS_PATH_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "UDS path length {len} >= {MAX_UDS_PATH_BYTES} bytes: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct HostServicesClient {
    inner: v2::host_services_client::HostServicesClient<Channel>,
}

impl HostServicesClient {
    pub async fn connect_uds(sock_path: &Path) -> Result<Self, std::io::Error> {
        let sock = sock_path.to_path_buf();
        let endpoint = Endpoint::try_from("http://[::]:50051").map_err(std::io::Error::other)?;
        let channel = endpoint
            .connect_with_connector(service_fn(move |_: Uri| {
                let p = sock.clone();
                async move {
                    let stream = UnixStream::connect(p).await?;
                    Ok::<_, std::io::Error>(hyper_util::rt::TokioIo::new(stream))
                }
            }))
            .await
            .map_err(std::io::Error::other)?;
        Ok(Self {
            inner: v2::host_services_client::HostServicesClient::new(channel),
        })
    }

    pub async fn connect_from_env() -> Result<Option<Self>, std::io::Error> {
        let Some(raw) = std::env::var_os(crate::env::ENV_HOST_SOCK).filter(|v| !v.is_empty())
        else {
            return Ok(None);
        };
        Self::connect_uds(Path::new(&raw)).await.map(Some)
    }

    pub async fn solve_antibot(
        &self,
        req: v2::AntiBotSolveRequest,
    ) -> SdkResult<v2::AntiBotSolveResponse> {
        let mut client = self.inner.clone();
        Ok(client.solve_anti_bot(req).await?.into_inner())
    }

    /// Redacts `event.error` before sending it to the host.
    pub async fn report_diagnostic_event(
        &self,
        mut event: v2::DiagnosticEvent,
        redactor: &Redactor,
    ) -> SdkResult<()> {
        if let Some(err) = event.error.as_mut() {
            redactor.redact_diagnostic_error(err);
        }
        let mut client = self.inner.clone();
        client.report_diagnostic_event(event).await?;
        Ok(())
    }
}

/// Lazily-connected, cached `HostServicesClient` (zero cold-start cost).
#[derive(Debug, Default)]
pub struct HostServicesSlot {
    sock: Option<PathBuf>,
    cell: OnceCell<HostServicesClient>,
}

impl HostServicesSlot {
    #[must_use]
    pub fn new(sock: Option<PathBuf>) -> Self {
        Self {
            sock,
            cell: OnceCell::new(),
        }
    }

    /// `Ok(None)` when the host did not provide a `HostServices` socket.
    pub async fn get(&self) -> SdkResult<Option<HostServicesClient>> {
        let Some(sock) = self.sock.as_deref() else {
            return Ok(None);
        };
        let client = self
            .cell
            .get_or_try_init(|| HostServicesClient::connect_uds(sock))
            .await
            .map_err(|e| SdkError::Transport(format!("connect HostServices: {e}")))?;
        Ok(Some(client.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_overlong_uds_paths() {
        assert!(validate_uds_path(Path::new("/tmp/w.sock")).is_ok());
        let long = format!("/tmp/{}", "a".repeat(120));
        assert!(validate_uds_path(Path::new(&long)).is_err());
    }

    #[tokio::test]
    async fn slot_without_socket_is_none() {
        assert!(HostServicesSlot::new(None).get().await.unwrap().is_none());
    }
}
