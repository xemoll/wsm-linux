//! Small, sandboxed WebDAV server used by `hayate share`.
//!
//! The server exposes a single host directory to a macOS guest (typically over
//! QEMU user networking) so Finder can mount it as a network volume.

mod handlers;
mod locks;
mod path;
pub mod protocol;
#[cfg(test)]
mod tests;
pub mod transfer;
mod xml;

pub use transfer::{sanitize_filename, serve_transfer, serve_transfer_blocking, TransferConfig};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use base64::Engine as _;

use locks::Lock;

/// Configuration for the WebDAV share server.
#[derive(Debug, Clone)]
pub struct ShareConfig {
    pub root: PathBuf,
    pub bind: String,
    pub port: u16,
    pub read_only: bool,
    pub user: Option<String>,
    pub password: Option<String>,
}

pub(crate) struct ShareState {
    pub root: PathBuf,
    pub read_only: bool,
    /// Expected base64 payload of `user:password` for HTTP Basic auth.
    pub auth_b64: Option<String>,
    pub locks: Mutex<HashMap<String, Lock>>,
}

impl ShareState {
    fn new(root: PathBuf, cfg: &ShareConfig) -> Self {
        let auth_b64 = if cfg.user.is_some() || cfg.password.is_some() {
            let user = cfg.user.as_deref().unwrap_or("");
            let password = cfg.password.as_deref().unwrap_or("");
            Some(base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}")))
        } else {
            None
        };
        Self {
            root,
            read_only: cfg.read_only,
            auth_b64,
            locks: Mutex::new(HashMap::new()),
        }
    }
}

fn authorized(state: &ShareState, headers: &HeaderMap) -> bool {
    let Some(expected) = &state.auth_b64 else {
        return true;
    };
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some((scheme, credentials)) = value.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("basic") && credentials.trim() == expected
}

fn unauthorized() -> Response {
    let mut response = handlers::error(StatusCode::UNAUTHORIZED, "Unauthorized");
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Hayate\""),
    );
    response
}

async fn handle(State(state): State<Arc<ShareState>>, req: Request<Body>) -> Response {
    if !authorized(&state, req.headers()) {
        return unauthorized();
    }
    let (parts, body) = req.into_parts();
    let method = parts.method.clone();
    let result = match method.as_str() {
        "OPTIONS" => {
            handlers::drain_body(body).await;
            Ok(handlers::options_response())
        }
        "PROPFIND" => handlers::propfind(&state, parts, body).await,
        "GET" => {
            handlers::drain_body(body).await;
            handlers::get_or_head(&state, parts, false).await
        }
        "HEAD" => {
            handlers::drain_body(body).await;
            handlers::get_or_head(&state, parts, true).await
        }
        "PUT" => handlers::put(&state, parts, body).await,
        "MKCOL" => handlers::mkcol(&state, parts, body).await,
        "DELETE" => handlers::delete(&state, parts, body).await,
        "COPY" => handlers::copy_or_move(&state, parts, body, false).await,
        "MOVE" => handlers::copy_or_move(&state, parts, body, true).await,
        "LOCK" => handlers::lock(&state, parts, body).await,
        "UNLOCK" => handlers::unlock(&state, parts, body).await,
        _ => {
            handlers::drain_body(body).await;
            Err(handlers::method_not_allowed())
        }
    };
    result.unwrap_or_else(|response| response)
}

fn router(state: Arc<ShareState>) -> Router {
    Router::new().fallback(handle).with_state(state)
}

async fn prepare_root(root: &Path) -> anyhow::Result<PathBuf> {
    tokio::fs::create_dir_all(root)
        .await
        .with_context(|| format!("failed to create share root {}", root.display()))?;
    tokio::fs::canonicalize(root)
        .await
        .with_context(|| format!("failed to resolve share root {}", root.display()))
}

/// Bind and serve the WebDAV share until the server stops.
pub async fn serve(cfg: ShareConfig) -> anyhow::Result<()> {
    let root = prepare_root(&cfg.root).await?;
    let state = Arc::new(ShareState::new(root.clone(), &cfg));
    let app = router(state);
    let listener = tokio::net::TcpListener::bind((cfg.bind.as_str(), cfg.port))
        .await
        .with_context(|| format!("failed to bind WebDAV server on {}:{}", cfg.bind, cfg.port))?;
    let addr = listener
        .local_addr()
        .context("failed to resolve WebDAV listen address")?;
    eprintln!(
        "Hayate WebDAV: serving {} on http://{}/",
        root.display(),
        addr
    );
    axum::serve(listener, app)
        .await
        .context("WebDAV server failed")?;
    Ok(())
}

/// Build a Tokio runtime and serve the WebDAV share on it.
pub fn serve_blocking(cfg: ShareConfig) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .context("failed to start async runtime")?;
    runtime.block_on(serve(cfg))
}

/// Generate `byte_count` random bytes as lowercase hex.
pub(crate) fn random_hex(byte_count: usize) -> String {
    use rand::RngCore;
    let mut bytes = vec![0u8; byte_count];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(byte_count * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}
