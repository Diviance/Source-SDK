//! MangaVault extension SDK v2: author-facing `Source` trait plus a UDS gRPC worker runtime.
//!
//! ```ignore
//! let cfg = ExtensionConfig::from_toml_str(include_str!("../extension.toml"))?;
//! let runtime = ExtensionBuilder::new(cfg.to_extension_info("commit", "built-at"))
//!     .source(MySource)
//!     .build()?;
//! mv_ext_sdk::run(runtime).await
//! ```

pub mod config;
pub mod context;
pub mod env;
pub mod error;
pub mod host_services;
pub mod image;
pub mod metadata;
pub mod prefs;
pub mod redact;
pub mod server;
pub mod source;

pub use async_trait::async_trait;
pub use mv_ext_proto as proto;
pub use mv_ext_proto::{PROTOCOL_VERSION, v2};
pub use secrecy::{ExposeSecret, SecretString};

pub use config::{ActivationMode, ConfigError, ExtensionConfig};
pub use context::RequestCtx;
pub use env::WorkerEnv;
pub use error::{DiagnosticErrorBuilder, SdkError, SdkResult};
pub use host_services::{HostServicesClient, HostServicesSlot, validate_uds_path};
pub use image::{
    ImageBoxStream, ImageFrameSender, MAX_IMAGE_CHUNK, image_stream_channel, send_data,
    send_metadata, stream_image_bytes,
};
pub use metadata::{
    ChapterInfoBuilder, MangaDetailsBuilder, normalize_decimal_str, parse_work_status,
    parse_work_type,
};
pub use prefs::{
    Preferences, pref_multi_select, pref_password, pref_select, pref_string, pref_toggle,
    string_value,
};
pub use redact::Redactor;
pub use server::{run, serve_uds};
pub use source::{ExtensionBuilder, ExtensionRuntime, Source};
