# mv-ext-sdk (Source-SDK v2)

Rust SDK and shared workspace crates for MangaVault extension workers.

## Workspace crates

- `mv-ext-proto` – generated `mangavault.sourceext.v2` Tonic/Prost types
  (`proto/sourceext/v2/sourceext.proto` is wire-identical to `Server/crates/mv-ext-host`) plus
  `DiagnosticError` ⇄ `tonic::Status` helpers. Compiled with `protox`, so no `protoc` binary is needed.
- `mv-ext-sdk` – author API & worker runtime:
  - `Source` trait (all RPCs default to "unsupported"), `ExtensionBuilder`, `run`
  - `RequestCtx`: preferences, redactor, non-fatal `warn()`, upstream counters, lazy reverse
    `HostServices` client
  - `metadata`: typed `MangaDetailsBuilder`, `ChapterInfoBuilder`, `parse_work_status`,
    `parse_work_type`, and `normalize_decimal_str` covering all 11 structured metadata families
  - `Preferences`: secret/password values are only readable via `get_secret` and are masked in `Debug`
  - `Redactor`: scrubs secrets, sensitive URL params, headers and `debug_context` keys
  - `ExtensionConfig`: `extension.toml` parsing
  - UDS server: per-RPC `catch_unwind`, automatic redaction of errors/warnings, `0600` socket
- `mv-ext-http` – rate-limited HTTP client (`MvHttpClient`), challenge detector (`detect_challenge`),
  atomic cookie/User-Agent persistence (`SessionStore`), reverse `HostServices.SolveAntiBot` bridge
  with concurrent solve coalescing, and MIME-sniffed image streaming.
- `mv-ext-html` – diagnostic-aware HTML parser (`HtmlDoc` / `ExtractCtx`, `ElemRef`) built on
  `scraper`: required selectors emit `IssueKind::SiteLayoutChanged` with redacted context,
  optional selectors emit `ResponseMeta` warnings (`optional_selector_miss`), plus `next_data`,
  `strip_html_to_text`, `unescape_html_recursive`, and `best_srcset_url`.
- `mv-ext-themes` – reusable theme engines (`MadaraTheme` supporting `AjaxWithFallback` /
  `NewEndpoint` / `NoAjax` + dynamic genres + grouped quality sections, `MangaKTheme`, and
  `MangaTaroTheme` with automatic HTTP 403 `Date` clock-skew sync), plus `date`, `chapter`, and
  `filter` helpers.

## Worker environment

| Variable | Meaning |
| :-- | :-- |
| `MANGAVAULT_EXTENSION_ID` | extension id |
| `MANGAVAULT_WORKER_SOCK` | UDS path the worker must listen on |
| `MANGAVAULT_HOST_SOCK` | reverse `HostServices` UDS (optional) |
| `MANGAVAULT_STATE_DIR` / `MANGAVAULT_CACHE_DIR` | persistent / disposable storage |
| `MANGAVAULT_BROWSER_PATH` | Chromium path when `requires_browser` |

## Usage

```rust
let cfg = ExtensionConfig::from_toml_str(include_str!("../extension.toml"))?;
let runtime = ExtensionBuilder::new(cfg.to_extension_info("commit", "built-at"))
    .source(MySource)
    .build()?;
mv_ext_sdk::run(runtime).await
```

Release builds must keep `panic = "unwind"`.
