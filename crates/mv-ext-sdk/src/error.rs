//! SDK error type and fluent `DiagnosticError` builder.

use crate::redact::Redactor;
use mv_ext_proto::v2;
use std::collections::HashMap;
use tonic::Status;

#[derive(Debug, thiserror::Error)]
pub enum SdkError {
    #[error("{}: {}", .0.code, .0.summary)]
    Diagnostic(Box<v2::DiagnosticError>),
    #[error("{0} is not supported")]
    Unimplemented(String),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type SdkResult<T> = Result<T, SdkError>;

impl From<Status> for SdkError {
    fn from(status: Status) -> Self {
        match mv_ext_proto::diagnostic_from_status(&status) {
            Some(diag) => Self::Diagnostic(Box::new(diag)),
            None => Self::Transport(status.message().to_owned()),
        }
    }
}

impl From<v2::DiagnosticError> for SdkError {
    fn from(diag: v2::DiagnosticError) -> Self {
        Self::Diagnostic(Box::new(diag))
    }
}

impl SdkError {
    #[must_use]
    pub fn unimplemented(op: &str) -> Self {
        Self::Unimplemented(op.to_owned())
    }

    /// Converts into a redacted `tonic::Status`. Empty `source_id`s are filled from `source_id`.
    #[must_use]
    pub fn into_status(self, redactor: &Redactor, source_id: &str) -> Status {
        match self {
            Self::Diagnostic(diag) => {
                let mut diag = *diag;
                if diag.source_id.is_empty() {
                    diag.source_id = source_id.to_owned();
                }
                redactor.redact_diagnostic_error(&mut diag);
                mv_ext_proto::diagnostic_to_status(diag)
            }
            Self::Unimplemented(op) => Status::unimplemented(redactor.redact_text(&op)),
            Self::InvalidArgument(m) => Status::invalid_argument(redactor.redact_text(&m)),
            Self::Transport(m) => Status::unavailable(redactor.redact_text(&m)),
            Self::Io(e) => Status::internal(redactor.redact_text(&e.to_string())),
        }
    }
}

/// Fluent builder for `v2::DiagnosticError`.
#[derive(Debug, Clone)]
pub struct DiagnosticErrorBuilder {
    inner: v2::DiagnosticError,
}

impl DiagnosticErrorBuilder {
    #[must_use]
    pub fn new(
        source_id: &str,
        kind: v2::IssueKind,
        code: &str,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            inner: v2::DiagnosticError {
                source_id: source_id.to_owned(),
                kind: kind as i32,
                code: code.to_owned(),
                summary: summary.into(),
                remediation_hint: String::new(),
                retryable: false,
                retry_after_ms: 0,
                upstream_status: None,
                debug_context: HashMap::new(),
            },
        }
    }

    #[must_use]
    pub fn remediation(mut self, hint: impl Into<String>) -> Self {
        self.inner.remediation_hint = hint.into();
        self
    }

    #[must_use]
    pub fn retryable(mut self, retryable: bool) -> Self {
        self.inner.retryable = retryable;
        self
    }

    #[must_use]
    pub fn retry_after_ms(mut self, ms: i64) -> Self {
        self.inner.retry_after_ms = ms;
        self
    }

    #[must_use]
    pub fn upstream_status(mut self, status: i32) -> Self {
        self.inner.upstream_status = Some(status);
        self
    }

    #[must_use]
    pub fn context(mut self, key: &str, value: impl Into<String>) -> Self {
        self.inner
            .debug_context
            .insert(key.to_owned(), value.into());
        self
    }

    #[must_use]
    pub fn build(self) -> v2::DiagnosticError {
        self.inner
    }

    #[must_use]
    pub fn into_err(self) -> SdkError {
        SdkError::Diagnostic(Box::new(self.inner))
    }
}

macro_rules! kind_ctor {
    ($($name:ident => $kind:ident),+ $(,)?) => {
        impl DiagnosticErrorBuilder {
            $(
                #[must_use]
                pub fn $name(source_id: &str, code: &str, summary: impl Into<String>) -> Self {
                    Self::new(source_id, v2::IssueKind::$kind, code, summary)
                }
            )+
        }
        impl SdkError {
            $(
                #[must_use]
                pub fn $name(source_id: &str, code: &str, summary: impl Into<String>) -> Self {
                    DiagnosticErrorBuilder::$name(source_id, code, summary).into_err()
                }
            )+
        }
    };
}

kind_ctor! {
    site_layout_changed => SiteLayoutChanged,
    antibot_challenge => AntibotChallenge,
    auth_expired => AuthExpired,
    domain_changed => DomainChanged,
    rate_limited => RateLimited,
    crypto_or_signing_broken => CryptoOrSigningBroken,
    upstream_server_error => UpstreamServerError,
    dependency_missing => DependencyMissing,
    extension_bug => ExtensionBug,
    content_unavailable => ContentUnavailable,
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::SecretString;

    #[test]
    fn builder_and_status_redaction() {
        let err =
            DiagnosticErrorBuilder::site_layout_changed("src", "selector_miss", "x token=zzz")
                .remediation("check")
                .retryable(true)
                .retry_after_ms(5)
                .upstream_status(200)
                .context("selector", "h1")
                .context("cookie", "a=b")
                .into_err();
        let r = Redactor::new([SecretString::from("pw".to_owned())]);
        let status = err.into_status(&r, "fallback");
        let diag = mv_ext_proto::diagnostic_from_status(&status).unwrap();
        assert_eq!(diag.source_id, "src");
        assert_eq!(diag.kind, v2::IssueKind::SiteLayoutChanged as i32);
        assert!(!diag.summary.contains("zzz"));
        assert!(!diag.debug_context.contains_key("cookie"));
        assert_eq!(diag.debug_context["selector"], "h1");
    }

    #[test]
    fn fills_empty_source_id_and_maps_codes() {
        let r = Redactor::default();
        let s = SdkError::unimplemented("GetFilters").into_status(&r, "s");
        assert_eq!(s.code(), tonic::Code::Unimplemented);
        let s = SdkError::rate_limited("", "rl", "slow").into_status(&r, "fallback");
        let d = mv_ext_proto::diagnostic_from_status(&s).unwrap();
        assert_eq!(d.source_id, "fallback");
        assert_eq!(s.code(), tonic::Code::ResourceExhausted);
    }
}
