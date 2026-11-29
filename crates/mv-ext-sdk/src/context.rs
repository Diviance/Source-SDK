//! Per-request context handed to every `Source` handler.

use crate::env::WorkerEnv;
use crate::error::{DiagnosticErrorBuilder, SdkResult};
use crate::host_services::{HostServicesClient, HostServicesSlot};
use crate::prefs::Preferences;
use crate::redact::Redactor;
use mv_ext_proto::v2;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

pub struct RequestCtx {
    source_id: String,
    env: Arc<WorkerEnv>,
    prefs: Preferences,
    redactor: Redactor,
    host_services: Arc<HostServicesSlot>,
    warnings: Mutex<Vec<v2::DiagnosticWarning>>,
    present_optional_fields: Mutex<BTreeSet<String>>,
    upstream_requests: AtomicI64,
    upstream_bytes: AtomicI64,
}

impl RequestCtx {
    #[must_use]
    pub fn new(
        source_id: String,
        env: Arc<WorkerEnv>,
        prefs: Preferences,
        redactor: Redactor,
        host_services: Arc<HostServicesSlot>,
    ) -> Self {
        Self {
            source_id,
            env,
            prefs,
            redactor,
            host_services,
            warnings: Mutex::new(Vec::new()),
            present_optional_fields: Mutex::new(BTreeSet::new()),
            upstream_requests: AtomicI64::new(0),
            upstream_bytes: AtomicI64::new(0),
        }
    }

    #[must_use]
    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    #[must_use]
    pub fn env(&self) -> &WorkerEnv {
        &self.env
    }

    #[must_use]
    pub fn prefs(&self) -> &Preferences {
        &self.prefs
    }

    #[must_use]
    pub fn redactor(&self) -> &Redactor {
        &self.redactor
    }

    pub async fn host_services(&self) -> SdkResult<Option<HostServicesClient>> {
        self.host_services.get().await
    }

    /// Records a non-fatal warning (e.g. an optional selector miss on a `200 OK` page).
    pub fn warn(&self, code: &str, field: &str, message: &str) {
        self.warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(v2::DiagnosticWarning {
                code: code.to_owned(),
                field: field.to_owned(),
                message: message.to_owned(),
            });
    }

    /// Records a populated optional field for the host's metadata drift baseline.
    pub fn record_optional_field(&self, field: &str) {
        self.present_optional_fields
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(field.to_owned());
    }

    pub fn record_upstream(&self, requests: i64, bytes: i64) {
        self.upstream_requests
            .fetch_add(requests, Ordering::Relaxed);
        self.upstream_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Builds a redacted `ResponseMeta` from accumulated warnings and counters.
    #[must_use]
    pub fn build_response_meta(&self) -> v2::ResponseMeta {
        let mut meta = v2::ResponseMeta {
            warnings: self
                .warnings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            present_optional_fields: self
                .present_optional_fields
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .cloned()
                .collect(),
            upstream_requests: self.upstream_requests.load(Ordering::Relaxed),
            upstream_bytes: self.upstream_bytes.load(Ordering::Relaxed),
        };
        self.redactor.redact_response_meta(&mut meta);
        meta
    }

    /// Starts a `DiagnosticError` pre-filled with this request's `source_id`.
    #[must_use]
    pub fn error(
        &self,
        kind: v2::IssueKind,
        code: &str,
        summary: impl Into<String>,
    ) -> DiagnosticErrorBuilder {
        DiagnosticErrorBuilder::new(&self.source_id, kind, code, summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::SecretString;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn meta_accumulates_and_redacts() {
        let ctx = RequestCtx::new(
            "s".to_owned(),
            Arc::new(WorkerEnv::default()),
            Preferences::new(HashMap::new(), HashSet::new()),
            Redactor::new([SecretString::from("topsecret".to_owned())]),
            Arc::new(HostServicesSlot::new(None)),
        );
        ctx.warn("c", "f", "leak topsecret ?token=abc");
        ctx.record_upstream(2, 100);
        ctx.record_upstream(1, 50);
        let meta = ctx.build_response_meta();
        assert_eq!(meta.upstream_requests, 3);
        assert_eq!(meta.upstream_bytes, 150);
        let m = &meta.warnings[0].message;
        assert!(!m.contains("topsecret") && !m.contains("abc"));
        assert_eq!(
            ctx.error(v2::IssueKind::ExtensionBug, "x", "y")
                .build()
                .source_id,
            "s"
        );
    }
}
