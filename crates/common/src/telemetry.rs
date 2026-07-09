//! Process-wide tracing setup.
use std::sync::OnceLock;

use tracing_subscriber::{fmt, prelude::*, EnvFilter};

static INIT: OnceLock<()> = OnceLock::new();

/// Install the JSON tracing subscriber. Idempotent — safe to call from every
/// binary and repeatedly from tests. Filter comes from `RUST_LOG` (default
/// `info`).
pub fn init() {
    INIT.get_or_init(|| {
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(fmt::layer().json().with_target(true))
            .try_init();

        // rustls 0.23 needs an explicit CryptoProvider when more than one is linked
        // (ring via tokio-tungstenite, aws-lc-rs via reqwest/sqlx). Install ring once
        // for the whole process, before any TLS ws/DB connection is opened.
        if rustls::crypto::ring::default_provider()
            .install_default()
            .is_err()
        {
            tracing::debug!("rustls crypto provider already installed");
        }
    });
}
