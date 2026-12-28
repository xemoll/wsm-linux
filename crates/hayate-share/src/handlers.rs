//! WebDAV method handlers.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use axum::body::Body;
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio_util::io::ReaderStream;

use crate::locks::{self, Lock};
use crate::path::{
    decode_url_path, destination_segments, guess_mime, href_for, lock_key, resolve_existing,
    resolve_new,
};
use crate::protocol::{
    etag_matches, file_etag, parse_range_header, RangeResult, STAGING_PREFIX, STREAM_CHUNK_BYTES,
};
use crate::xml::{self, PropEntry};
use crate::ShareState;

pub(crate) type HandlerResult = Result<Response, Response>;

pub(crate) const ALLOW_METHODS: &str =
    "OPTIONS, GET, HEAD, PROPFIND, PUT, MKCOL, DELETE, COPY, MOVE, LOCK, UNLOCK";

const LOCK_BODY_LIMIT: usize = 64 * 1024;

pub(crate) fn error(status: StatusCode, message: &str) -> Response {
    let mut response = Response::new(Body::from(format!("{message}\n")));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

pub(crate) fn status_error(status: StatusCode) -> Response {
    error(status, status.canonical_reason().unwrap_or("Error"))
}

pub(crate) fn method_not_allowed() -> Response {
    let mut response = error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(ALLOW_METHODS));
    response
}

fn empty_response(status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

fn set_header(response: &mut Response, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

pub(crate) fn map_io_error(err: &io::Error) -> Response {
    let status = match err.kind() {
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
        io::ErrorKind::AlreadyExists => StatusCode::METHOD_NOT_ALLOWED,
        io::ErrorKind::StorageFull => StatusCode::INSUFFICIENT_STORAGE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    status_error(status)
}

pub(crate) async fn drain_body(body: Body) {
    let _ = axum::body::to_bytes(body, 64 * 1024).await;
}

pub(crate) fn options_response() -> Response {
    let mut response = empty_response(StatusCode::OK);
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("dav"),
        HeaderValue::from_static("1, 2"),
    );
    headers.insert(header::ALLOW, HeaderValue::from_static(ALLOW_METHODS));
    headers.insert(
        HeaderName::from_static("ms-author-via"),
        HeaderValue::from_static("DAV"),
    );
    response
}

pub(crate) async fn stream_file(
    mut file: tokio::fs::File,
    headers: &HeaderMap,
    meta: &std::fs::Metadata,
    head: bool,
) -> HandlerResult {
    let total = meta.len();
    let etag = file_etag(meta);
    let mut response = empty_response(StatusCode::OK);
    set_header(&mut response, header::ETAG, &etag);
    set_header(&mut response, header::ACCEPT_RANGES, "bytes");
    if headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| etag_matches(value, &etag))
    {
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        return Ok(response);
    }
    let range = header_str(headers, "range")
        .filter(|_| !head && !headers.contains_key(header::IF_RANGE))
        .map_or(RangeResult::Full, |raw| parse_range_header(raw, total));
    let length = match range {
        RangeResult::Full => total,
        RangeResult::Unsatisfiable => {
            *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            set_header(
                &mut response,
                header::CONTENT_RANGE,
                &format!("bytes */{total}"),
            );
            return Err(response);
        }
        RangeResult::Partial(span) => {
            if span.start > 0 {
                file.seek(io::SeekFrom::Start(span.start))
                    .await
                    .map_err(|err| map_io_error(&err))?;
            }
            *response.status_mut() = StatusCode::PARTIAL_CONTENT;
            set_header(
                &mut response,
                header::CONTENT_RANGE,
                &span.content_range_header(total),
            );
            span.len()
        }
    };
    set_header(&mut response, header::CONTENT_LENGTH, &length.to_string());
    if !head && length > 0 {
        *response.body_mut() = if length <= 16 * 1024 {
            let mut bytes = vec![0; length as usize];
            file.read_exact(&mut bytes)
                .await
                .map_err(|err| map_io_error(&err))?;
            Body::from(bytes)
        } else {
            let capacity = length.min(STREAM_CHUNK_BYTES as u64) as usize;
            Body::from_stream(ReaderStream::with_capacity(file.take(length), capacity))
        };
    }
    Ok(response)
}

pub(crate) async fn open_regular(
    path: &Path,
) -> Result<(tokio::fs::File, std::fs::Metadata), Response> {
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await
        .map_err(|err| map_io_error(&err))?;
    let meta = file.metadata().await.map_err(|err| map_io_error(&err))?;
    if meta.is_dir() {
        return Err(error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method Not Allowed on collection",
        ));
    }
    if !meta.is_file() {
        return Err(error(StatusCode::METHOD_NOT_ALLOWED, "Not a regular file"));
    }
    Ok((file, meta))
}

pub(crate) async fn get_or_head(state: &ShareState, parts: Parts, head: bool) -> HandlerResult {
    let segments = decode_url_path(parts.uri.path()).map_err(status_error)?;
    let existing = resolve_existing(&state.root, &segments)
        .await
        .map_err(status_error)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "Not Found"))?;
    let (file, meta) = open_regular(&existing.canonical).await?;
    let mut response = stream_file(file, &parts.headers, &meta, head).await?;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(guess_mime(&existing.lexical)),
    );
    if let Ok(modified) = meta.modified() {
        set_header(
            &mut response,
            header::LAST_MODIFIED,
            &httpdate::fmt_http_date(modified),
        );
    }
    Ok(response)
}

fn display_name_for(canonical: &Path, segments: &[String]) -> String {
    if let Some(last) = segments.last() {
        return last.clone();
    }
    canonical
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_owned())
}

fn prop_entry<'a>(
    segments: &[String],
    canonical: &Path,
    meta: &std::fs::Metadata,
    display_name: &'a str,
) -> PropEntry<'a> {
    let is_dir = meta.is_dir();
    let regular = meta.is_file();
    PropEntry {
        href: href_for(segments, is_dir),
        display_name,
        is_dir,
        modified: meta.modified().ok(),
        len: regular.then_some(meta.len()),
        etag: regular.then(|| file_etag(meta)),
        content_type: regular.then(|| guess_mime(canonical)),
    }
}

pub(crate) async fn propfind(state: &ShareState, parts: Parts, body: Body) -> HandlerResult {
    drain_body(body).await;
    let segments = decode_url_path(parts.uri.path()).map_err(status_error)?;
    let existing = resolve_existing(&state.root, &segments)
        .await
        .map_err(status_error)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "Not Found"))?;
    let meta = tokio::fs::metadata(&existing.canonical)
        .await
        .map_err(|_| error(StatusCode::NOT_FOUND, "Not Found"))?;
    let depth_zero = header_str(&parts.headers, "depth")
        .map(|value| value.trim() == "0")
        .unwrap_or(false);

    let root = state.root.clone();
    let xml_body = tokio::task::spawn_blocking(move || {
        let root_display = display_name_for(&existing.canonical, &segments);
        let mut children = Vec::new();
        let mut entries: Vec<PropEntry<'_>> = Vec::new();
        entries.push(prop_entry(
            &segments,
            &existing.canonical,
            &meta,
            &root_display,
        ));

        if !depth_zero && meta.is_dir() {
            for entry in std::fs::read_dir(&existing.canonical)? {
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if !name.starts_with(STAGING_PREFIX) {
                    children.push((name, entry));
                }
            }
            children.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, entry) in &children {
                let Ok(mut child_meta) = entry.metadata() else {
                    continue;
                };
                let mut child = entry.path();
                if child_meta.is_symlink() {
                    let Ok(resolved) = child.canonicalize() else {
                        continue;
                    };
                    if !resolved.starts_with(&root) || crate::path::is_staging(&resolved) {
                        continue;
                    }
                    let Ok(meta) = resolved.symlink_metadata() else {
                        continue;
                    };
                    if meta.is_symlink() {
                        continue;
                    }
                    child_meta = meta;
                    child = resolved;
                }
                let mut child_segments = segments.clone();
                child_segments.push(name.clone());
                entries.push(prop_entry(&child_segments, &child, &child_meta, name));
            }
        }

        Ok::<_, io::Error>(xml::propfind_xml(&entries))
    })
    .await
    .map_err(|_| status_error(StatusCode::INTERNAL_SERVER_ERROR))?
    .map_err(|err| map_io_error(&err))?;
    let mut response = Response::new(Body::from(xml_body));
    *response.status_mut() = StatusCode::MULTI_STATUS;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=\"utf-8\""),
    );
    Ok(response)
}

pub(crate) async fn write_body(
    file: &mut tokio::fs::File,
    body: Body,
    start: u64,
    expected: Option<u64>,
) -> Result<u64, Response> {
    const ZERO_BLOCK: &[u8; 16384] = &[0; 16384];
    let capacity = expected.unwrap_or(u64::MAX).min(STREAM_CHUNK_BYTES as u64) as usize;
    let mut writer = BufWriter::with_capacity(capacity, file);
    let mut written = 0u64;
    let mut seek = start != 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| error(StatusCode::BAD_REQUEST, "Upload interrupted"))?;
        if expected.is_some_and(|len| chunk.len() as u64 > len - written) {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "Upload exceeds declared length",
            ));
        }
        for block in chunk.chunks(ZERO_BLOCK.len()) {
            if (seek || block.len() >= 4096) && block == &ZERO_BLOCK[..block.len()] {
                seek = true;
            } else {
                if seek {
                    writer
                        .seek(io::SeekFrom::Start(start + written))
                        .await
                        .map_err(|err| map_io_error(&err))?;
                    seek = false;
                }
                writer
                    .write_all(block)
                    .await
                    .map_err(|err| map_io_error(&err))?;
            }
            written += block.len() as u64;
        }
    }
    if expected.is_some_and(|len| written != len) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "Upload shorter than declared length",
        ));
    }
    writer.flush().await.map_err(|err| map_io_error(&err))?;
    if seek {
        writer
            .into_inner()
            .set_len(start + written)
            .await
            .map_err(|err| map_io_error(&err))?;
    }
    Ok(written)
}

pub(crate) async fn put(state: &ShareState, parts: Parts, body: Body) -> HandlerResult {
    let segments = decode_url_path(parts.uri.path()).map_err(status_error)?;
    if state.read_only {
        return Err(error(StatusCode::FORBIDDEN, "Read-only share"));
    }
    let key = lock_key(&segments);
    locks::check_writable(&state.locks, &[&key], &parts.headers).map_err(status_error)?;

    let existing = resolve_existing(&state.root, &segments)
        .await
        .map_err(status_error)?;
    let (target_path, overwritten) = match existing {
        Some(found) => {
            let meta = tokio::fs::metadata(&found.canonical)
                .await
                .map_err(|_| error(StatusCode::CONFLICT, "Conflict"))?;
            if meta.is_dir() {
                return Err(error(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "Target is a directory",
                ));
            }
            if !meta.is_file() {
                return Err(error(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "Target is not a regular file",
                ));
            }
            (found.canonical, true)
        }
        None => (
            resolve_new(&state.root, &segments)
                .await
                .map_err(status_error)?,
            false,
        ),
    };

    crate::transfer::stream_body_to_file(target_path, body, &parts.headers, None).await?;
    let status = if overwritten {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    };
    Ok(empty_response(status))
}

pub(crate) async fn mkcol(state: &ShareState, parts: Parts, body: Body) -> HandlerResult {
    drain_body(body).await;
    let segments = decode_url_path(parts.uri.path()).map_err(status_error)?;
    if state.read_only {
        return Err(error(StatusCode::FORBIDDEN, "Read-only share"));
    }
    let key = lock_key(&segments);
    locks::check_writable(&state.locks, &[&key], &parts.headers).map_err(status_error)?;
    if resolve_existing(&state.root, &segments)
        .await
        .map_err(status_error)?
        .is_some()
    {
        return Err(error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Resource already exists",
        ));
    }
    let path = resolve_new(&state.root, &segments)
        .await
        .map_err(status_error)?;
    match tokio::fs::create_dir(&path).await {
        Ok(()) => Ok(empty_response(StatusCode::CREATED)),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Resource already exists",
        )),
        Err(err) => Err(map_io_error(&err)),
    }
}

pub(crate) async fn delete(state: &ShareState, parts: Parts, body: Body) -> HandlerResult {
    drain_body(body).await;
    let segments = decode_url_path(parts.uri.path()).map_err(status_error)?;
    if segments.is_empty() {
        return Err(error(
            StatusCode::FORBIDDEN,
            "Refusing to delete share root",
        ));
    }
    if state.read_only {
        return Err(error(StatusCode::FORBIDDEN, "Read-only share"));
    }
    let key = lock_key(&segments);
    locks::check_writable(&state.locks, &[&key], &parts.headers).map_err(status_error)?;

    let existing = resolve_existing(&state.root, &segments)
        .await
        .map_err(status_error)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "Not Found"))?;
    let entry_meta = tokio::fs::symlink_metadata(&existing.lexical)
        .await
        .map_err(|err| map_io_error(&err))?;
    if entry_meta.file_type().is_symlink() {
        tokio::fs::remove_file(&existing.lexical)
            .await
            .map_err(|err| map_io_error(&err))?;
    } else if entry_meta.is_dir() {
        tokio::fs::remove_dir_all(&existing.lexical)
            .await
            .map_err(|err| map_io_error(&err))?;
    } else {
        tokio::fs::remove_file(&existing.lexical)
            .await
            .map_err(|err| map_io_error(&err))?;
    }
    Ok(empty_response(StatusCode::NO_CONTENT))
}

fn parse_overwrite(headers: &HeaderMap) -> Result<bool, StatusCode> {
    match header_str(headers, "overwrite") {
        None => Ok(true),
        Some(value) => {
            let value = value.trim();
            if value.eq_ignore_ascii_case("T") {
                Ok(true)
            } else if value.eq_ignore_ascii_case("F") {
                Ok(false)
            } else {
                Err(StatusCode::BAD_REQUEST)
            }
        }
    }
}

pub(crate) async fn copy_or_move(
    state: &ShareState,
    parts: Parts,
    body: Body,
    is_move: bool,
) -> HandlerResult {
    drain_body(body).await;
    let segments = decode_url_path(parts.uri.path()).map_err(status_error)?;
    if is_move && state.read_only {
        return Err(error(StatusCode::FORBIDDEN, "Read-only share"));
    }
    let destination_value = header_str(&parts.headers, "destination")
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "Missing Destination header"))?;
    let dest_segments = destination_segments(destination_value).map_err(status_error)?;
    if dest_segments.is_empty() {
        return Err(error(StatusCode::FORBIDDEN, "Invalid destination"));
    }
    let overwrite = parse_overwrite(&parts.headers).map_err(status_error)?;

    let src_key = lock_key(&segments);
    let dest_key = lock_key(&dest_segments);
    if is_move {
        locks::check_writable(&state.locks, &[&src_key, &dest_key], &parts.headers)
            .map_err(status_error)?;
    } else {
        locks::check_writable(&state.locks, &[&dest_key], &parts.headers).map_err(status_error)?;
    }

    let source = resolve_existing(&state.root, &segments)
        .await
        .map_err(status_error)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "Not Found"))?;
    let src_entry_meta = tokio::fs::symlink_metadata(&source.lexical)
        .await
        .map_err(|err| map_io_error(&err))?;
    let src_meta = tokio::fs::metadata(&source.canonical)
        .await
        .map_err(|err| map_io_error(&err))?;
    if !src_meta.is_dir() && !src_meta.is_file() {
        return Err(error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Unsupported source type",
        ));
    }

    let dest_existing = resolve_existing(&state.root, &dest_segments)
        .await
        .map_err(status_error)?;
    if dest_existing.is_some() && !overwrite {
        return Err(error(
            StatusCode::PRECONDITION_FAILED,
            "Destination already exists",
        ));
    }
    let dest_path = match &dest_existing {
        Some(found) => {
            if paths_overlap(&source.canonical, &found.canonical) {
                return Err(error(
                    StatusCode::FORBIDDEN,
                    "Source and destination overlap",
                ));
            }
            found.lexical.clone()
        }
        None => {
            let new_path = resolve_new(&state.root, &dest_segments)
                .await
                .map_err(status_error)?;
            if paths_overlap(&source.canonical, &new_path) {
                return Err(error(
                    StatusCode::FORBIDDEN,
                    "Source and destination overlap",
                ));
            }
            new_path
        }
    };
    let dest_existed = dest_existing.is_some();

    if let Some(found) = &dest_existing {
        remove_existing_dest(found).await?;
    }

    let recursive = if is_move {
        true
    } else {
        header_str(&parts.headers, "depth")
            .map(|value| value.trim() != "0")
            .unwrap_or(true)
    };

    if is_move {
        match tokio::fs::rename(&source.lexical, &dest_path).await {
            Ok(()) => {}
            Err(_) => {
                // Cross-device or otherwise non-atomic fallback: copy + delete.
                let root = state.root.clone();
                let src = source.canonical.clone();
                let dst = dest_path.clone();
                let copied = tokio::task::spawn_blocking(move || {
                    let mut visited = HashSet::new();
                    copy_entry_sync(&root, &src, &dst, true, &mut visited)
                })
                .await;
                match copied {
                    Ok(Ok(())) => {
                        let removal = if src_entry_meta.file_type().is_symlink()
                            || !src_entry_meta.is_dir()
                        {
                            tokio::fs::remove_file(&source.lexical).await
                        } else {
                            tokio::fs::remove_dir_all(&source.lexical).await
                        };
                        if let Err(err) = removal {
                            let _ = remove_dest_path(&dest_path).await;
                            return Err(map_io_error(&err));
                        }
                    }
                    Ok(Err(err)) => {
                        let _ = remove_dest_path(&dest_path).await;
                        return Err(map_copy_error(err));
                    }
                    Err(_) => {
                        let _ = remove_dest_path(&dest_path).await;
                        return Err(error(StatusCode::INTERNAL_SERVER_ERROR, "Copy task failed"));
                    }
                }
            }
        }
    } else {
        let root = state.root.clone();
        let src = source.canonical.clone();
        let dst = dest_path.clone();
        let copied = tokio::task::spawn_blocking(move || {
            let mut visited = HashSet::new();
            copy_entry_sync(&root, &src, &dst, recursive, &mut visited)
        })
        .await;
        match copied {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = remove_dest_path(&dest_path).await;
                return Err(map_copy_error(err));
            }
            Err(_) => {
                let _ = remove_dest_path(&dest_path).await;
                return Err(error(StatusCode::INTERNAL_SERVER_ERROR, "Copy task failed"));
            }
        }
    }

    let status = if dest_existed {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    };
    Ok(empty_response(status))
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

async fn remove_existing_dest(found: &crate::path::Existing) -> Result<(), Response> {
    let entry_meta = tokio::fs::symlink_metadata(&found.lexical)
        .await
        .map_err(|err| map_io_error(&err))?;
    if entry_meta.file_type().is_symlink() || !entry_meta.is_dir() {
        tokio::fs::remove_file(&found.lexical)
            .await
            .map_err(|err| map_io_error(&err))
    } else {
        tokio::fs::remove_dir_all(&found.lexical)
            .await
            .map_err(|err| map_io_error(&err))
    }
}

async fn remove_dest_path(path: &Path) -> io::Result<()> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            tokio::fs::remove_dir_all(path).await
        }
        Ok(_) => tokio::fs::remove_file(path).await,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

enum CopyError {
    Escape,
    Io(io::Error),
}

fn map_copy_error(err: CopyError) -> Response {
    match err {
        CopyError::Escape => error(StatusCode::FORBIDDEN, "Forbidden"),
        CopyError::Io(err) => map_io_error(&err),
    }
}

fn copy_entry_sync(
    root: &Path,
    src: &Path,
    dst: &Path,
    recursive: bool,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), CopyError> {
    let meta = std::fs::symlink_metadata(src).map_err(CopyError::Io)?;
    let canonical = if meta.file_type().is_symlink() {
        let canonical = std::fs::canonicalize(src).map_err(|_| CopyError::Escape)?;
        if !canonical.starts_with(root) {
            return Err(CopyError::Escape);
        }
        canonical
    } else {
        src.to_path_buf()
    };
    let meta = if canonical != src {
        std::fs::metadata(&canonical).map_err(CopyError::Io)?
    } else {
        meta
    };
    if meta.is_file() {
        std::fs::copy(&canonical, dst).map_err(CopyError::Io)?;
        return Ok(());
    }
    if !meta.is_dir() {
        return Ok(());
    }
    let canonical = std::fs::canonicalize(&canonical).map_err(CopyError::Io)?;
    if !canonical.starts_with(root) {
        return Err(CopyError::Escape);
    }
    if !visited.insert(canonical.clone()) {
        // A symlink loop pointing back at an already copied directory.
        return Ok(());
    }
    std::fs::create_dir(dst).map_err(CopyError::Io)?;
    if !recursive {
        return Ok(());
    }
    let entries = std::fs::read_dir(&canonical).map_err(CopyError::Io)?;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let name = entry.file_name();
        if name
            .as_encoded_bytes()
            .starts_with(STAGING_PREFIX.as_bytes())
        {
            continue;
        }
        let child = canonical.join(&name);
        let child_target = match std::fs::symlink_metadata(&child) {
            Ok(child_meta) if child_meta.file_type().is_symlink() => {
                match std::fs::canonicalize(&child) {
                    Ok(target) if target.starts_with(root) && !crate::path::is_staging(&target) => {
                        target
                    }
                    _ => return Err(CopyError::Escape),
                }
            }
            Ok(_) => child,
            Err(_) => continue,
        };
        let target_meta = match std::fs::metadata(&child_target) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        let dst_child = dst.join(&name);
        if target_meta.is_dir() {
            copy_entry_sync(root, &child_target, &dst_child, true, visited)?;
        } else if target_meta.is_file() {
            std::fs::copy(&child_target, &dst_child).map_err(CopyError::Io)?;
        }
    }
    Ok(())
}

fn lock_response(lock: &Lock) -> Response {
    let xml_body = xml::lockdiscovery_xml(lock);
    let mut response = Response::new(Body::from(xml_body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=\"utf-8\""),
    );
    response.headers_mut().insert(
        HeaderName::from_static("timeout"),
        HeaderValue::from_static("Second-3600"),
    );
    set_header(
        &mut response,
        HeaderName::from_static("lock-token"),
        &format!("<{}>", lock.token),
    );
    response
}

pub(crate) async fn lock(state: &ShareState, parts: Parts, body: Body) -> HandlerResult {
    let segments = decode_url_path(parts.uri.path()).map_err(status_error)?;
    let raw_body = axum::body::to_bytes(body, LOCK_BODY_LIMIT)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "Invalid lock request body"))?;
    let body_text = String::from_utf8_lossy(&raw_body);
    let key = lock_key(&segments);
    let href = href_for(&segments, false);
    let tokens = locks::request_tokens(&parts.headers);
    let owner = xml::extract_owner(&body_text);
    let now = Instant::now();
    let mut map = state
        .locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks::prune(&mut map, now);

    if body_text.trim().is_empty() {
        let refreshed = match map.get_mut(&key) {
            Some(existing) if tokens.iter().any(|token| token == &existing.token) => {
                existing.refresh(now);
                Some(existing.clone())
            }
            _ => None,
        };
        if let Some(lock) = refreshed {
            drop(map);
            return Ok(lock_response(&lock));
        }
        if map
            .values()
            .any(|held| locks::paths_related(&held.path, &key))
        {
            return Err(error(StatusCode::LOCKED, "Locked"));
        }
        return Err(error(StatusCode::BAD_REQUEST, "Missing lock token"));
    }

    if let Some(existing) = map.get_mut(&key) {
        if tokens.iter().any(|token| token == &existing.token) {
            existing.refresh(now);
            let lock = existing.clone();
            drop(map);
            return Ok(lock_response(&lock));
        }
    }
    if map
        .values()
        .any(|held| locks::paths_related(&held.path, &key))
    {
        return Err(error(StatusCode::LOCKED, "Locked"));
    }
    let lock = Lock::new(locks::new_lock_token(), owner, key.clone(), href, now);
    map.insert(key, lock.clone());
    drop(map);
    Ok(lock_response(&lock))
}

pub(crate) async fn unlock(state: &ShareState, parts: Parts, body: Body) -> HandlerResult {
    drain_body(body).await;
    let segments = decode_url_path(parts.uri.path()).map_err(status_error)?;
    let key = lock_key(&segments);
    let token = header_str(&parts.headers, "lock-token")
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "Missing Lock-Token header"))?
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_owned();
    let now = Instant::now();
    let mut map = state
        .locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks::prune(&mut map, now);
    let matched = matches!(map.get(&key), Some(held) if held.token == token);
    if matched {
        map.remove(&key);
        Ok(empty_response(StatusCode::NO_CONTENT))
    } else {
        Err(error(StatusCode::CONFLICT, "Lock token not found"))
    }
}
