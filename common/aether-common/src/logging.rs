//! Logging setup shared by all binaries.
//!
//! Policy (SECURITY.md §Logging): never log key material, profile contents,
//! tokens, or packet payloads. Secrets are wrapped in types whose `Debug`
//! output is redacted, so accidental `?value` logging is safe.

use tracing_subscriber::{fmt, EnvFilter};

/// `RUST_LOG` overrides `default_filter`. `json = true` emits one JSON object
/// per line (for journald / log shippers).
pub fn init(default_filter: &str, json: bool) {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));
    let builder = fmt().with_env_filter(filter).with_target(false);
    let res = if json {
        builder.json().try_init()
    } else {
        builder.try_init()
    };
    let _ = res;
}
