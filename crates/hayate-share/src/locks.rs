//! In-memory WebDAV write locks.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode};
use rand::RngCore;

pub(crate) const LOCK_TIMEOUT_SECS: u64 = 3600;

#[derive(Debug, Clone)]
pub(crate) struct Lock {
    pub token: String,
    pub owner: Option<String>,
    /// Normalized lock key, e.g. "/dir/file.txt" or "/".
    pub path: String,
    pub href: String,
    pub expires_at: Instant,
}

impl Lock {
    pub(crate) fn new(
        token: String,
        owner: Option<String>,
        path: String,
        href: String,
        now: Instant,
    ) -> Self {
        Self {
            token,
            owner,
            path,
            href,
            expires_at: now + Duration::from_secs(LOCK_TIMEOUT_SECS),
        }
    }

    pub(crate) fn refresh(&mut self, now: Instant) {
        self.expires_at = now + Duration::from_secs(LOCK_TIMEOUT_SECS);
    }
}

/// Generate an `opaquelocktoken:<uuid-v4-like>` token.
pub(crate) fn new_lock_token() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let range = |start: usize, end: usize| -> String {
        bytes[start..end]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    format!(
        "opaquelocktoken:{}-{}-{}-{}-{}",
        range(0, 4),
        range(4, 6),
        range(6, 8),
        range(8, 10),
        range(10, 16)
    )
}

/// True when `ancestor` equals or contains `path` as a path-segment prefix.
pub(crate) fn is_ancestor(ancestor: &str, path: &str) -> bool {
    if ancestor == "/" {
        return true;
    }
    if ancestor == path {
        return true;
    }
    match path.strip_prefix(ancestor) {
        Some(rest) => rest.starts_with('/'),
        None => false,
    }
}

/// True when one path is the same as, an ancestor of, or a descendant of the other.
pub(crate) fn paths_related(a: &str, b: &str) -> bool {
    is_ancestor(a, b) || is_ancestor(b, a)
}

/// Drop expired locks. Locks are kept in the map keyed by normalized path.
pub(crate) fn prune(locks: &mut HashMap<String, Lock>, now: Instant) {
    locks.retain(|_, lock| lock.expires_at > now);
}

/// Extract lock tokens from `If` and `Lock-Token` headers.
pub(crate) fn request_tokens(headers: &HeaderMap) -> Vec<String> {
    let mut tokens = Vec::new();
    for name in ["if", "lock-token"] {
        for value in headers.get_all(name) {
            if let Ok(text) = value.to_str() {
                collect_tokens(text, &mut tokens);
            }
        }
    }
    tokens.sort();
    tokens.dedup();
    tokens
}

fn collect_tokens(text: &str, out: &mut Vec<String>) {
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        match after.find('>') {
            Some(end) => {
                let token = after[..end].trim();
                if !token.is_empty() {
                    out.push(token.to_owned());
                }
                rest = &after[end + 1..];
            }
            None => break,
        }
    }
    let bare = text.trim();
    if !bare.contains('<') && bare.starts_with("opaquelocktoken:") {
        let token = bare.trim_end_matches('>').trim();
        if !token.is_empty() {
            out.push(token.to_owned());
        }
    }
}

/// Reject a write when any active lock touches one of `paths` and the request
/// does not carry that lock's token.
pub(crate) fn check_writable(
    locks: &Mutex<HashMap<String, Lock>>,
    paths: &[&str],
    headers: &HeaderMap,
) -> Result<(), StatusCode> {
    let tokens = request_tokens(headers);
    let now = Instant::now();
    let mut map = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    prune(&mut map, now);
    for lock in map.values() {
        let touches = paths.iter().any(|path| paths_related(&lock.path, path));
        if touches && !tokens.iter().any(|token| token == &lock.token) {
            return Err(StatusCode::LOCKED);
        }
    }
    Ok(())
}
