//! URL path decoding and sandboxed filesystem path resolution.

use std::io;
use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, CONTROLS};

const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'\\')
    .add(b'^')
    .add(b'|')
    .add(b'[')
    .add(b']');

/// An existing filesystem target inside the share root.
#[derive(Debug, Clone)]
pub(crate) struct Existing {
    /// Canonical path (symlinks resolved); guaranteed to be inside the root.
    pub canonical: PathBuf,
    /// Path joined onto the root from the request segments.
    pub lexical: PathBuf,
}

pub(crate) fn is_staging(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name.as_encoded_bytes()
            .starts_with(crate::protocol::STAGING_PREFIX.as_bytes())
    })
}

/// Percent-decode a URL path and normalize it into safe path segments.
///
/// Rejects invalid UTF-8 and NUL bytes (400) and `..` traversal segments (403).
pub(crate) fn decode_url_path(raw: &str) -> Result<Vec<String>, StatusCode> {
    let decoded = percent_decode_str(raw)
        .decode_utf8()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if decoded.contains('\0') {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut segments = Vec::new();
    for segment in decoded.split('/') {
        match segment {
            "" | "." => {}
            ".." => return Err(StatusCode::FORBIDDEN),
            name if name.starts_with(crate::protocol::STAGING_PREFIX) => {
                return Err(StatusCode::FORBIDDEN)
            }
            other => segments.push(other.to_owned()),
        }
    }
    Ok(segments)
}

/// Parse a WebDAV `Destination` header (absolute URL or absolute path).
pub(crate) fn destination_segments(value: &str) -> Result<Vec<String>, StatusCode> {
    let value = value.trim();
    if value.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let scheme_len = if value.len() >= 7 && value[..7].eq_ignore_ascii_case("http://") {
        Some(7)
    } else if value.len() >= 8 && value[..8].eq_ignore_ascii_case("https://") {
        Some(8)
    } else {
        None
    };
    let path_and_query = if let Some(len) = scheme_len {
        let after_scheme = &value[len..];
        match after_scheme.find('/') {
            Some(idx) => &after_scheme[idx..],
            None => "/",
        }
    } else if value.starts_with('/') {
        value
    } else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let path = path_and_query.split(['?', '#']).next().unwrap_or("/");
    decode_url_path(path)
}

/// Join validated segments onto the root (purely lexical).
pub(crate) fn join_segments(root: &Path, segments: &[String]) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in segments {
        path.push(segment);
    }
    path
}

/// Resolve a target that must already exist inside the root.
///
/// Returns `Ok(None)` when the target (or an ancestor) does not exist.
/// Returns `Err(FORBIDDEN)` when resolution escapes the root, hits a dangling
/// symlink, or otherwise cannot be verified as staying inside the root.
pub(crate) async fn resolve_existing(
    root: &Path,
    segments: &[String],
) -> Result<Option<Existing>, StatusCode> {
    let lexical = join_segments(root, segments);
    match tokio::fs::canonicalize(&lexical).await {
        Ok(canonical) => {
            if canonical.starts_with(root) && !is_staging(&canonical) {
                Ok(Some(Existing { canonical, lexical }))
            } else {
                Err(StatusCode::FORBIDDEN)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // A dangling symlink is an entry we must not follow.
            match tokio::fs::symlink_metadata(&lexical).await {
                Ok(_) => Err(StatusCode::FORBIDDEN),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err(StatusCode::FORBIDDEN),
            }
        }
        Err(_) => Err(StatusCode::FORBIDDEN),
    }
}

/// Resolve the path a new entry would be created at.
///
/// The nearest existing ancestor (the parent) is canonicalized and required to
/// stay inside the root; its canonical location is used for the result.
pub(crate) async fn resolve_new(root: &Path, segments: &[String]) -> Result<PathBuf, StatusCode> {
    let Some((name, parent_segments)) = segments.split_last() else {
        return Err(StatusCode::FORBIDDEN);
    };
    let parent_lexical = join_segments(root, parent_segments);
    let parent_canonical = match tokio::fs::canonicalize(&parent_lexical).await {
        Ok(parent) => parent,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(StatusCode::CONFLICT),
        Err(_) => return Err(StatusCode::FORBIDDEN),
    };
    if !parent_canonical.starts_with(root) {
        return Err(StatusCode::FORBIDDEN);
    }
    let meta = tokio::fs::metadata(&parent_canonical)
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    if !meta.is_dir() {
        return Err(StatusCode::CONFLICT);
    }
    Ok(parent_canonical.join(name))
}

/// Percent-encode a normalized path into a DAV href.
pub(crate) fn href_for(segments: &[String], is_dir: bool) -> String {
    if segments.is_empty() {
        return "/".to_owned();
    }
    let mut href = String::new();
    for segment in segments {
        href.push('/');
        href.extend(utf8_percent_encode(segment, PATH_SEGMENT_ENCODE_SET));
    }
    if is_dir {
        href.push('/');
    }
    href
}

/// In-memory lock key for a normalized path (no trailing slash except root).
pub(crate) fn lock_key(segments: &[String]) -> String {
    if segments.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", segments.join("/"))
    }
}

/// Guess a MIME type from a file name's extension.
pub(crate) fn guess_mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html") | Some("htm") => "text/html",
        Some("txt") | Some("md") | Some("log") => "text/plain",
        Some("css") => "text/css",
        Some("js") | Some("mjs") => "text/javascript",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("zip") => "application/zip",
        Some("gz") => "application/gzip",
        _ => "application/octet-stream",
    }
}
