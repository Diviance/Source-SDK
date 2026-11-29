//! Generated `mangavault.sourceext.v2` Protobuf/Tonic types plus diagnostic status helpers.
//!
//! The `.proto` file is wire-identical to the host's copy in `Server/crates/mv-ext-host`.

use prost::Message;
use std::time::Duration;
use tonic::metadata::MetadataValue;
use tonic::{Code, Status};

pub const PROTOCOL_VERSION: u32 = 2;
pub const MAX_GRPC_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// Binary gRPC metadata key carrying a serialized `v2::DiagnosticError`.
pub const DIAGNOSTIC_ERROR_HEADER: &str = "mv-diagnostic-error-bin";

#[allow(clippy::large_enum_variant)]
pub mod v2 {
    tonic::include_proto!("mangavault.sourceext.v2");
}

/// Encodes a `v2::DiagnosticError` into a `tonic::Status` using binary metadata.
#[must_use]
pub fn diagnostic_to_status(err: v2::DiagnosticError) -> Status {
    let grpc_code = match v2::IssueKind::try_from(err.kind).unwrap_or(v2::IssueKind::Unspecified) {
        v2::IssueKind::RateLimited => Code::ResourceExhausted,
        v2::IssueKind::ContentUnavailable => Code::NotFound,
        v2::IssueKind::AuthExpired => Code::Unauthenticated,
        v2::IssueKind::DependencyMissing => Code::FailedPrecondition,
        v2::IssueKind::ExtensionBug => Code::Internal,
        v2::IssueKind::AntibotChallenge
        | v2::IssueKind::UpstreamServerError
        | v2::IssueKind::DomainChanged => Code::Unavailable,
        v2::IssueKind::SiteLayoutChanged
        | v2::IssueKind::CryptoOrSigningBroken
        | v2::IssueKind::Unspecified => Code::Unknown,
    };

    let mut metadata = tonic::metadata::MetadataMap::new();
    let encoded = err.encode_to_vec();
    metadata.insert_bin(DIAGNOSTIC_ERROR_HEADER, MetadataValue::from_bytes(&encoded));
    Status::with_metadata(grpc_code, err.summary, metadata)
}

/// Extracts a `v2::DiagnosticError` from `tonic::Status` binary metadata if present.
#[must_use]
pub fn diagnostic_from_status(status: &Status) -> Option<v2::DiagnosticError> {
    let raw = status.metadata().get_bin(DIAGNOSTIC_ERROR_HEADER)?;
    let bytes = raw.to_bytes().ok()?;
    v2::DiagnosticError::decode(bytes.as_ref()).ok()
}

/// Returns the retry-after duration if `retry_after_ms > 0`.
#[must_use]
pub fn retry_after_duration(diag: &v2::DiagnosticError) -> Option<Duration> {
    if diag.retry_after_ms > 0 {
        Some(Duration::from_millis(diag.retry_after_ms as u64))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn diag(kind: v2::IssueKind) -> v2::DiagnosticError {
        v2::DiagnosticError {
            source_id: "s".to_owned(),
            kind: kind as i32,
            code: "c".to_owned(),
            summary: "sum".to_owned(),
            remediation_hint: "fix".to_owned(),
            retryable: true,
            retry_after_ms: 150,
            upstream_status: Some(429),
            debug_context: HashMap::from([("k".to_owned(), "v".to_owned())]),
        }
    }

    #[test]
    fn status_roundtrip_all_issue_kinds() {
        let expected = [
            (v2::IssueKind::Unspecified, Code::Unknown),
            (v2::IssueKind::SiteLayoutChanged, Code::Unknown),
            (v2::IssueKind::AntibotChallenge, Code::Unavailable),
            (v2::IssueKind::AuthExpired, Code::Unauthenticated),
            (v2::IssueKind::DomainChanged, Code::Unavailable),
            (v2::IssueKind::RateLimited, Code::ResourceExhausted),
            (v2::IssueKind::CryptoOrSigningBroken, Code::Unknown),
            (v2::IssueKind::UpstreamServerError, Code::Unavailable),
            (v2::IssueKind::DependencyMissing, Code::FailedPrecondition),
            (v2::IssueKind::ExtensionBug, Code::Internal),
            (v2::IssueKind::ContentUnavailable, Code::NotFound),
        ];
        for (kind, code) in expected {
            let original = diag(kind);
            let status = diagnostic_to_status(original.clone());
            assert_eq!(status.code(), code, "{kind:?}");
            let decoded = diagnostic_from_status(&status).expect("decode");
            assert_eq!(decoded, original);
        }
    }

    #[test]
    fn retry_after_only_when_positive() {
        let mut d = diag(v2::IssueKind::RateLimited);
        assert_eq!(retry_after_duration(&d), Some(Duration::from_millis(150)));
        d.retry_after_ms = 0;
        assert_eq!(retry_after_duration(&d), None);
    }

    #[test]
    fn plain_status_has_no_diagnostic() {
        assert!(diagnostic_from_status(&Status::internal("x")).is_none());
    }
}
