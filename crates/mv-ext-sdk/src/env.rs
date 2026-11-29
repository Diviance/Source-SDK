//! Environment contract between the MangaVault host supervisor and extension workers.

use std::path::PathBuf;

pub const ENV_EXTENSION_ID: &str = "MANGAVAULT_EXTENSION_ID";
pub const ENV_WORKER_SOCK: &str = "MANGAVAULT_WORKER_SOCK";
pub const ENV_HOST_SOCK: &str = "MANGAVAULT_HOST_SOCK";
pub const ENV_STATE_DIR: &str = "MANGAVAULT_STATE_DIR";
pub const ENV_STATE_DIR_ALT: &str = "MANGAVAULT_EXTENSION_STATE_DIR";
pub const ENV_CACHE_DIR: &str = "MANGAVAULT_CACHE_DIR";
pub const ENV_CACHE_DIR_ALT: &str = "MANGAVAULT_EXTENSION_CACHE_DIR";
pub const ENV_BROWSER_PATH: &str = "MANGAVAULT_BROWSER_PATH";

/// Values the host passes to a worker via its (cleared) process environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerEnv {
    pub extension_id: Option<String>,
    pub worker_sock: Option<PathBuf>,
    pub host_sock: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub browser_path: Option<PathBuf>,
}

fn var_path(primary: &str, alt: Option<&str>) -> Option<PathBuf> {
    let read = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    read(primary).or_else(|| alt.and_then(read))
}

impl WorkerEnv {
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            extension_id: std::env::var(ENV_EXTENSION_ID)
                .ok()
                .filter(|v| !v.is_empty()),
            worker_sock: var_path(ENV_WORKER_SOCK, None),
            host_sock: var_path(ENV_HOST_SOCK, None),
            state_dir: var_path(ENV_STATE_DIR, Some(ENV_STATE_DIR_ALT)),
            cache_dir: var_path(ENV_CACHE_DIR, Some(ENV_CACHE_DIR_ALT)),
            browser_path: var_path(ENV_BROWSER_PATH, None),
        }
    }

    /// Returns the worker UDS path or an I/O error naming the missing variable.
    pub fn require_worker_sock(&self) -> Result<PathBuf, std::io::Error> {
        self.worker_sock.clone().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{ENV_WORKER_SOCK} must be set"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_worker_sock_errors_when_missing() {
        let env = WorkerEnv::default();
        assert!(env.require_worker_sock().is_err());
        let env = WorkerEnv {
            worker_sock: Some(PathBuf::from("/tmp/w.sock")),
            ..Default::default()
        };
        assert_eq!(
            env.require_worker_sock().unwrap(),
            PathBuf::from("/tmp/w.sock")
        );
    }
}
