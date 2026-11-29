//! Shared rate-limited HTTP client, challenge detector, cookie/UA persistence, and
//! reverse `HostServices` anti-bot bridge for MangaVault extensions.

pub mod challenge;
pub mod client;
pub mod config;
pub mod response;
pub mod session;

pub use challenge::{ChallengeKind, detect_challenge};
pub use client::{HttpRequest, MvHttpClient, path_and_query, resolve_image_mime, sniff_image_mime};
pub use config::{DEFAULT_USER_AGENT, HttpConfig, RateLimitConfig};
pub use response::HttpResponse;
pub use session::SessionStore;
