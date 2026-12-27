//! Dedicated streaming HTTP transfer server for moving apps & files between
//! the macOS guest (`http://10.0.2.2:<port>/`) and the Linux host.
//!
//! All uploads and downloads stream directly between the TCP socket and disk
//! (`tokio::fs::File` + `ReaderStream`), keeping process RAM flat even for
//! multi-gigabyte `.app.zip`, `.dmg`, or `.pkg` transfers.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::Router;
use futures_util::StreamExt;
use percent_encoding::percent_decode_str;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio_util::io::ReaderStream;

use crate::protocol::{
    content_disposition_attachment, etag_matches, is_temp_upload_name, mime_type_for,
    parse_range_header, weak_etag, RangeResult, STREAM_CHUNK_BYTES,
};

/// Configuration for the dedicated program/file transfer server.
#[derive(Debug, Clone)]
pub struct TransferConfig {
    pub root: PathBuf,
    pub bind: String,
    pub port: u16,
    pub user: Option<String>,
    pub password: Option<String>,
}

struct TransferState {
    root: PathBuf,
    auth_b64: Option<String>,
}

impl TransferState {
    fn new(root: PathBuf, cfg: &TransferConfig) -> Self {
        use base64::Engine as _;
        let auth_b64 = if cfg.user.is_some() || cfg.password.is_some() {
            let user = cfg.user.as_deref().unwrap_or("");
            let password = cfg.password.as_deref().unwrap_or("");
            Some(base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}")))
        } else {
            None
        };
        Self { root, auth_b64 }
    }
}

fn authorized(state: &TransferState, headers: &HeaderMap) -> bool {
    let Some(expected) = &state.auth_b64 else {
        return true;
    };
    let Some(val) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let Some((scheme, creds)) = val.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("basic") && creds.trim() == expected
}

fn unauthorized() -> Response {
    let mut res = (StatusCode::UNAUTHORIZED, "Unauthorized\n").into_response();
    res.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Hayate Transfer\""),
    );
    res
}

/// Strictly validate a single filename (no directory traversal, slashes, or control chars).
pub fn sanitize_filename(raw: &str) -> Option<String> {
    let decoded = percent_decode_str(raw).decode_utf8().ok()?;
    let name = decoded.trim();
    if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
        return None;
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return None;
    }
    if name.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(name.to_string())
}

fn safe_path(root: &Path, raw_name: &str) -> Option<(String, PathBuf)> {
    let name = sanitize_filename(raw_name)?;
    let path = root.join(&name);
    if path.parent() != Some(root) {
        return None;
    }
    Some((name, path))
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn transfer_ui(port: u16) -> Html<String> {
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Hayate Transfer — :{port}</title>
<style>
  :root {{ color-scheme: dark; --bg:#0e1116; --card:#161b22; --bd:#2d333b; --fg:#e6edf3; --muted:#8b949e; --acc:#58a6ff; --ok:#3fb950; --err:#f85149; }}
  * {{ box-sizing: border-box; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }}
  body {{ margin:0; padding:24px; background:var(--bg); color:var(--fg); max-width:860px; margin:0 auto; }}
  h1 {{ margin:0 0 4px; font-size:22px; }}
  .sub {{ color:var(--muted); font-size:13px; margin-bottom:20px; }}
  .card {{ background:var(--card); border:1px solid var(--bd); border-radius:12px; padding:18px; margin-bottom:16px; }}
  .drop {{ border:2px dashed var(--bd); border-radius:10px; padding:32px; text-align:center; cursor:pointer; transition:.15s; }}
  .drop.over {{ border-color:var(--acc); background:rgba(88,166,255,.08); }}
  button, .btn {{ background:var(--acc); color:#0b1017; border:0; border-radius:8px; padding:7px 12px; font-weight:600; cursor:pointer; text-decoration:none; font-size:13px; }}
  .btn-del {{ background:transparent; color:var(--err); border:1px solid var(--bd); }}
  table {{ width:100%; border-collapse:collapse; font-size:13px; }}
  th, td {{ text-align:left; padding:8px 6px; border-bottom:1px solid var(--bd); }}
  code {{ background:#0b0e14; padding:2px 6px; border-radius:6px; font-size:12px; color:#a5d6ff; word-break:break-all; }}
  .bar {{ height:6px; background:#0b0e14; border-radius:4px; overflow:hidden; margin-top:10px; display:none; }}
  .bar > div {{ height:100%; width:0%; background:var(--ok); transition:width .1s; }}
  #msg {{ font-size:13px; margin-top:8px; color:var(--muted); }}
</style>
</head>
<body>
<h1>疾風 Hayate Transfer</h1>
<div class="sub">Dedicated streaming transfer port (<code>:{port}</code>) — move installed macOS apps, <code>.dmg</code>, <code>.pkg</code>, <code>.zip</code>, and files directly to/from your Linux host.</div>

<div class="card">
  <div id="drop" class="drop">
    <div><strong>Drop files here</strong> or click to choose</div>
    <div style="color:var(--muted);font-size:12px;margin-top:6px;">Streams directly to host disk (low RAM usage)</div>
    <input id="file" type="file" multiple hidden>
  </div>
  <div class="bar" id="bar"><div id="fill"></div></div>
  <div id="msg"></div>
</div>

<div class="card">
  <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:6px;">
    <span style="font-size:13px;font-weight:600;">Transfer an installed macOS .app from Terminal</span>
    <button id="copy-cmd" onclick="copyCmd()">Copy</button>
  </div>
  <code id="ditto-cmd">ditto -c -k --sequesterRsrc --keepParent "/Applications/AppName.app" /tmp/AppName.zip &amp;&amp; curl -T /tmp/AppName.zip http://10.0.2.2:{port}/files/AppName.zip</code>
</div>

<div class="card">
  <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:8px;">
    <strong>Files on host</strong>
    <button onclick="refresh()">Refresh</button>
  </div>
  <table>
    <thead><tr><th>Name</th><th>Type</th><th>Size</th><th>Actions</th></tr></thead>
    <tbody id="list"><tr><td colspan="4" style="color:var(--muted)">Loading…</td></tr></tbody>
  </table>
</div>

<script>
const fmt = b => b < 1024 ? b + ' B' : b < 1048576 ? (b/1024).toFixed(1) + ' KiB' : b < 1073741824 ? (b/1048576).toFixed(1) + ' MiB' : (b/1073741824).toFixed(2) + ' GiB';
const badge = n => {{
  const l = n.toLowerCase();
  if (l.endsWith('.app.zip') || l.endsWith('.app.tar.gz')) return 'APP';
  if (l.endsWith('.dmg')) return 'DMG';
  if (l.endsWith('.pkg')) return 'PKG';
  if (l.endsWith('.zip') || l.endsWith('.tar.gz')) return 'ARCHIVE';
  return 'FILE';
}};
const esc = s => String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;');
const drop = document.getElementById('drop'), fileInput = document.getElementById('file'), msg = document.getElementById('msg');
drop.onclick = () => fileInput.click();
drop.ondragover = e => {{ e.preventDefault(); drop.classList.add('over'); }};
drop.ondragleave = () => drop.classList.remove('over');
drop.ondrop = e => {{ e.preventDefault(); drop.classList.remove('over'); uploadFiles(e.dataTransfer.files); }};
fileInput.onchange = () => uploadFiles(fileInput.files);

async function copyCmd() {{
  const text = document.getElementById('ditto-cmd').textContent;
  const btn = document.getElementById('copy-cmd');
  try {{
    await navigator.clipboard.writeText(text);
    btn.textContent = 'Copied!';
  }} catch (_) {{
    const ta = document.createElement('textarea');
    ta.value = text;
    document.body.appendChild(ta);
    ta.select();
    document.execCommand('copy');
    ta.remove();
    btn.textContent = 'Copied!';
  }}
  setTimeout(() => {{ btn.textContent = 'Copy'; }}, 1500);
}}

function putWithProgress(f, onProgress) {{
  return new Promise((resolve, reject) => {{
    const xhr = new XMLHttpRequest();
    xhr.open('PUT', '/files/' + encodeURIComponent(f.name));
    xhr.upload.onprogress = e => {{ if (e.lengthComputable) onProgress(e.loaded, e.total); }};
    xhr.onload = () => resolve(xhr);
    xhr.onerror = () => reject(new Error('network error'));
    xhr.send(f);
  }});
}}

async function uploadFiles(files) {{
  const bar = document.getElementById('bar'), fill = document.getElementById('fill');
  for (const f of files) {{
    bar.style.display = 'block'; fill.style.width = '2%';
    msg.textContent = 'Uploading ' + f.name + ' (' + fmt(f.size) + ')…';
    try {{
      const xhr = await putWithProgress(f, (loaded, total) => {{
        const pct = Math.max(2, Math.round((loaded / total) * 100));
        fill.style.width = pct + '%';
        msg.textContent = 'Uploading ' + f.name + ' — ' + pct + '% (' + fmt(loaded) + ' / ' + fmt(total) + ')';
      }});
      if (xhr.status >= 200 && xhr.status < 300) {{
        fill.style.width = '100%';
        msg.textContent = 'Uploaded ' + f.name + ' (' + fmt(f.size) + ')';
      }} else {{
        msg.textContent = 'Failed: ' + f.name + ' (HTTP ' + xhr.status + ')';
      }}
    }} catch (err) {{
      msg.textContent = 'Failed: ' + f.name + ' (' + err.message + ')';
    }}
  }}
  setTimeout(() => {{ bar.style.display = 'none'; }}, 1200);
  refresh();
}}

async function del(name) {{
  await fetch('/files/' + encodeURIComponent(name), {{ method: 'DELETE' }});
  refresh();
}}

async function refresh() {{
  const r = await fetch('/api/files');
  const data = await r.json();
  const tb = document.getElementById('list');
  if (!data.files.length) {{ tb.innerHTML = '<tr><td colspan="4" style="color:var(--muted)">Empty — drop a file above or use curl -T</td></tr>'; return; }}
  tb.innerHTML = data.files.map(f => {{
    const enc = encodeURIComponent(f.name);
    const jsName = f.name.replace(/\\/g, '\\\\').replace(/'/g, "\\'");
    return `<tr><td>${{esc(f.name)}}</td><td><span style="font-size:11px;padding:2px 6px;border-radius:4px;border:1px solid var(--border);color:var(--muted);">${{badge(f.name)}}</span></td><td>${{fmt(f.size)}}</td><td><a class="btn" href="/files/${{enc}}">Download</a> <button class="btn-del" onclick="del('${{jsName}}')">Delete</button></td></tr>`;
  }}).join('');
}}
refresh();
</script>
</body>
</html>"#
    );
    Html(html)
}

async fn ui_handler(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    Query(_q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let port = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.rsplit_once(':'))
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(8088);
    transfer_ui(port).into_response()
}

async fn list_files(State(state): State<Arc<TransferState>>, headers: HeaderMap) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let mut entries = Vec::new();
    let Ok(mut rd) = tokio::fs::read_dir(&state.root).await else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "cannot read transfer dir\n",
        )
            .into_response();
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_temp_upload_name(&name) {
            continue;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push((name, meta.len(), mtime));
    }
    entries.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let mut json = String::from("{\"files\":[");
    for (i, (name, size, mtime)) in entries.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            "{{\"name\":{},\"size\":{},\"modified\":{}}}",
            json_escape(name),
            size,
            mtime
        ));
    }
    json.push_str("]}");

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(json))
        .unwrap()
}

async fn stream_body_to_file(path: &Path, body: Body) -> Result<u64, Response> {
    let mut tmp = path.to_path_buf();
    let tmp_name = format!(
        ".{}.part-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        crate::random_hex(4)
    );
    tmp.set_file_name(tmp_name);

    let raw_file = tokio::fs::File::create(&tmp).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot create temp file: {e}\n"),
        )
            .into_response()
    })?;
    let mut file = BufWriter::with_capacity(STREAM_CHUNK_BYTES, raw_file);
    let mut written = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                drop(file);
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(
                    (StatusCode::BAD_REQUEST, format!("stream error: {e}\n")).into_response()
                );
            }
        };
        if let Err(e) = file.write_all(&bytes).await {
            drop(file);
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("write error: {e}\n"),
            )
                .into_response());
        }
        written += bytes.len() as u64;
    }
    if let Err(e) = file.flush().await {
        drop(file);
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("flush error: {e}\n"),
        )
            .into_response());
    }
    drop(file);
    if let Err(e) = tokio::fs::rename(&tmp, path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("rename error: {e}\n"),
        )
            .into_response());
    }
    Ok(written)
}

async fn put_file(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    AxumPath(raw_name): AxumPath<String>,
    body: Body,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let Some((name, path)) = safe_path(&state.root, &raw_name) else {
        return (StatusCode::BAD_REQUEST, "invalid filename\n").into_response();
    };
    match stream_body_to_file(&path, body).await {
        Ok(bytes) => {
            let json = format!(
                "{{\"ok\":true,\"name\":{},\"bytes\":{}}}",
                json_escape(&name),
                bytes
            );
            Response::builder()
                .status(StatusCode::CREATED)
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                .body(Body::from(json))
                .unwrap()
        }
        Err(resp) => resp,
    }
}

async fn upload_api(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    Query(q): Query<std::collections::HashMap<String, String>>,
    body: Body,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let raw_name = headers
        .get("x-filename")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| q.get("name").cloned())
        .unwrap_or_default();
    let Some((name, path)) = safe_path(&state.root, &raw_name) else {
        return (
            StatusCode::BAD_REQUEST,
            "missing or invalid filename (pass X-Filename header or ?name=)\n",
        )
            .into_response();
    };
    match stream_body_to_file(&path, body).await {
        Ok(bytes) => {
            let json = format!(
                "{{\"ok\":true,\"name\":{},\"bytes\":{}}}",
                json_escape(&name),
                bytes
            );
            Response::builder()
                .status(StatusCode::CREATED)
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                .body(Body::from(json))
                .unwrap()
        }
        Err(resp) => resp,
    }
}

async fn get_file(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    AxumPath(raw_name): AxumPath<String>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let Some((name, path)) = safe_path(&state.root, &raw_name) else {
        return (StatusCode::BAD_REQUEST, "invalid filename\n").into_response();
    };
    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "stat failed\n").into_response();
    };
    let total_len = meta.len();
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let etag = weak_etag(total_len, mtime_secs);

    if let Some(inm) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if etag_matches(inm, &etag) {
            return Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, etag)
                .body(Body::empty())
                .unwrap();
        }
    }

    let range_res = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|raw| parse_range_header(raw, total_len))
        .unwrap_or(RangeResult::Full);

    let mime = mime_type_for(&name);
    let disposition = content_disposition_attachment(&name);

    match range_res {
        RangeResult::Unsatisfiable => Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
            .body(Body::empty())
            .unwrap(),
        RangeResult::Partial(range) => {
            if file
                .seek(std::io::SeekFrom::Start(range.start))
                .await
                .is_err()
            {
                return (StatusCode::INTERNAL_SERVER_ERROR, "seek failed\n").into_response();
            }
            let limited = file.take(range.len());
            let stream = ReaderStream::with_capacity(limited, STREAM_CHUNK_BYTES);
            Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CONTENT_LENGTH, range.len().to_string())
                .header(header::CONTENT_RANGE, range.content_range_header(total_len))
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::ETAG, etag)
                .header(header::CONTENT_DISPOSITION, disposition)
                .body(Body::from_stream(stream))
                .unwrap()
        }
        RangeResult::Full => {
            let stream = ReaderStream::with_capacity(file, STREAM_CHUNK_BYTES);
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CONTENT_LENGTH, total_len.to_string())
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::ETAG, etag)
                .header(header::CONTENT_DISPOSITION, disposition)
                .body(Body::from_stream(stream))
                .unwrap()
        }
    }
}

async fn delete_file(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    AxumPath(raw_name): AxumPath<String>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let Some((_name, path)) = safe_path(&state.root, &raw_name) else {
        return (StatusCode::BAD_REQUEST, "invalid filename\n").into_response();
    };
    match tokio::fs::remove_file(&path).await {
        Ok(()) => (StatusCode::OK, "{\"ok\":true}\n").into_response(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            (StatusCode::NOT_FOUND, "not found\n").into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("delete error: {e}\n"),
        )
            .into_response(),
    }
}

async fn head_file(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    AxumPath(raw_name): AxumPath<String>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let Some((name, path)) = safe_path(&state.root, &raw_name) else {
        return (StatusCode::BAD_REQUEST, Body::empty()).into_response();
    };
    let Ok(meta) = tokio::fs::metadata(&path).await else {
        return (StatusCode::NOT_FOUND, Body::empty()).into_response();
    };
    if !meta.is_file() {
        return (StatusCode::NOT_FOUND, Body::empty()).into_response();
    }
    let len = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime_type_for(&name))
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, weak_etag(len, mtime))
        .header(
            header::CONTENT_DISPOSITION,
            content_disposition_attachment(&name),
        )
        .body(Body::empty())
        .unwrap()
}

/// Resumable chunk upload using `Content-Range: bytes <start>-<end>/<total>`.
async fn patch_file(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    AxumPath(raw_name): AxumPath<String>,
    body: Body,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized();
    }
    let Some((name, path)) = safe_path(&state.root, &raw_name) else {
        return (StatusCode::BAD_REQUEST, "invalid filename\n").into_response();
    };
    let Some(cr) = headers
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
    else {
        return (
            StatusCode::BAD_REQUEST,
            "missing Content-Range header (expected: bytes start-end/total)\n",
        )
            .into_response();
    };
    let Some(spec) = cr.trim().strip_prefix("bytes ") else {
        return (StatusCode::BAD_REQUEST, "invalid Content-Range unit\n").into_response();
    };
    let Some((span, total_s)) = spec.split_once('/') else {
        return (StatusCode::BAD_REQUEST, "invalid Content-Range format\n").into_response();
    };
    let Some((start_s, end_s)) = span.split_once('-') else {
        return (StatusCode::BAD_REQUEST, "invalid Content-Range span\n").into_response();
    };
    let (Ok(start), Ok(end), Ok(total)) = (
        start_s.trim().parse::<u64>(),
        end_s.trim().parse::<u64>(),
        total_s.trim().parse::<u64>(),
    ) else {
        return (StatusCode::BAD_REQUEST, "invalid Content-Range numbers\n").into_response();
    };
    if end < start || end >= total {
        return (
            StatusCode::RANGE_NOT_SATISFIABLE,
            "invalid Content-Range bounds\n",
        )
            .into_response();
    }
    let expected_len = end - start + 1;
    let raw_file = match tokio::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .await
    {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot open file: {e}\n"),
            )
                .into_response()
        }
    };
    let mut file = BufWriter::with_capacity(STREAM_CHUNK_BYTES, raw_file);
    if let Err(e) = file.seek(std::io::SeekFrom::Start(start)).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("seek failed: {e}\n"),
        )
            .into_response();
    }
    let mut written = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                return (StatusCode::BAD_REQUEST, format!("stream error: {e}\n")).into_response()
            }
        };
        if written.saturating_add(bytes.len() as u64) > expected_len {
            return (
                StatusCode::BAD_REQUEST,
                "chunk exceeds Content-Range length\n",
            )
                .into_response();
        }
        if let Err(e) = file.write_all(&bytes).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("write error: {e}\n"),
            )
                .into_response();
        }
        written += bytes.len() as u64;
    }
    if let Err(e) = file.flush().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("flush error: {e}\n"),
        )
            .into_response();
    }
    let current_size = tokio::fs::metadata(&path)
        .await
        .map(|m| m.len())
        .unwrap_or(start + written);
    let complete = current_size >= total;
    let json = format!(
        "{{\"ok\":true,\"name\":{},\"offset\":{},\"bytes\":{},\"total\":{},\"complete\":{complete}}}",
        json_escape(&name),
        start,
        written,
        total
    );
    Response::builder()
        .status(if complete {
            StatusCode::OK
        } else {
            StatusCode::PARTIAL_CONTENT
        })
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(json))
        .unwrap()
}

fn router(state: Arc<TransferState>) -> Router {
    Router::new()
        .route("/", get(ui_handler))
        .route("/api/files", get(list_files))
        .route("/api/upload", post(upload_api))
        .route(
            "/files/:name",
            put(put_file)
                .get(get_file)
                .head(head_file)
                .patch(patch_file)
                .delete(delete_file),
        )
        .with_state(state)
}

/// Bind and serve the dedicated streaming program/file transfer server.
pub async fn serve_transfer(cfg: TransferConfig) -> anyhow::Result<()> {
    let root = crate::prepare_root(&cfg.root).await?;
    let state = Arc::new(TransferState::new(root.clone(), &cfg));
    let app = router(state);
    let listener = tokio::net::TcpListener::bind((cfg.bind.as_str(), cfg.port))
        .await
        .with_context(|| {
            format!(
                "failed to bind transfer server on {}:{}",
                cfg.bind, cfg.port
            )
        })?;
    let addr = listener
        .local_addr()
        .context("failed to resolve transfer listen address")?;
    eprintln!(
        "Hayate Transfer: serving {} on http://{}/ (guest: http://10.0.2.2:{}/)",
        root.display(),
        addr,
        addr.port()
    );
    axum::serve(listener, app)
        .await
        .context("transfer server failed")?;
    Ok(())
}

/// Run the transfer server on a compact single-threaded Tokio runtime (minimal RAM).
pub fn serve_transfer_blocking(cfg: TransferConfig) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .context("failed to start transfer runtime")?;
    runtime.block_on(serve_transfer(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[test]
    fn sanitize_rejects_traversal() {
        assert_eq!(sanitize_filename("MyApp.zip"), Some("MyApp.zip".into()));
        assert_eq!(sanitize_filename("My%20App.dmg"), Some("My App.dmg".into()));
        assert_eq!(sanitize_filename("../evil"), None);
        assert_eq!(sanitize_filename("a/b"), None);
        assert_eq!(sanitize_filename("a\\b"), None);
        assert_eq!(sanitize_filename(".."), None);
        assert_eq!(sanitize_filename(""), None);
    }

    #[tokio::test]
    async fn put_list_get_delete_roundtrip() {
        let dir = std::env::temp_dir().join(format!("hayate-xfer-test-{}", crate::random_hex(6)));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let cfg = TransferConfig {
            root: dir.clone(),
            bind: "127.0.0.1".into(),
            port: 0,
            user: None,
            password: None,
        };
        let state = Arc::new(TransferState::new(dir.clone(), &cfg));

        let put_res = put_file(
            State(state.clone()),
            HeaderMap::new(),
            AxumPath("test-app.zip".into()),
            Body::from("hello-macos-app"),
        )
        .await;
        assert_eq!(put_res.status(), StatusCode::CREATED);

        let bad_res = put_file(
            State(state.clone()),
            HeaderMap::new(),
            AxumPath("../escape.zip".into()),
            Body::from("nope"),
        )
        .await;
        assert_eq!(bad_res.status(), StatusCode::BAD_REQUEST);

        let list_res = list_files(State(state.clone()), HeaderMap::new()).await;
        assert_eq!(list_res.status(), StatusCode::OK);
        let list_body = to_bytes(list_res.into_body(), 4096).await.unwrap();
        let list_str = String::from_utf8(list_body.to_vec()).unwrap();
        assert!(list_str.contains("test-app.zip"), "{list_str}");

        let get_res = get_file(
            State(state.clone()),
            HeaderMap::new(),
            AxumPath("test-app.zip".into()),
        )
        .await;
        assert_eq!(get_res.status(), StatusCode::OK);
        let got = to_bytes(get_res.into_body(), 4096).await.unwrap();
        assert_eq!(&got[..], b"hello-macos-app");

        let del_res = delete_file(
            State(state.clone()),
            HeaderMap::new(),
            AxumPath("test-app.zip".into()),
        )
        .await;
        assert_eq!(del_res.status(), StatusCode::OK);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn auth_and_upload_api_work() {
        let dir = std::env::temp_dir().join(format!("hayate-xfer-auth-{}", crate::random_hex(6)));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let cfg = TransferConfig {
            root: dir.clone(),
            bind: "127.0.0.1".into(),
            port: 0,
            user: Some("hayate".into()),
            password: Some("secret".into()),
        };
        let state = Arc::new(TransferState::new(dir.clone(), &cfg));

        let unauth = list_files(State(state.clone()), HeaderMap::new()).await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let mut headers = HeaderMap::new();
        use base64::Engine as _;
        let tok = base64::engine::general_purpose::STANDARD.encode("hayate:secret");
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Basic {tok}")).unwrap(),
        );
        headers.insert("x-filename", HeaderValue::from_static("App.dmg"));

        let up = upload_api(
            State(state.clone()),
            headers.clone(),
            Query(std::collections::HashMap::new()),
            Body::from("dmg-bytes"),
        )
        .await;
        assert_eq!(up.status(), StatusCode::CREATED);

        let got = get_file(State(state), headers, AxumPath("App.dmg".into())).await;
        assert_eq!(got.status(), StatusCode::OK);
        let bytes = to_bytes(got.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], b"dmg-bytes");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn range_and_etag_304_support() {
        let dir = std::env::temp_dir().join(format!("hayate-xfer-range-{}", crate::random_hex(6)));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let cfg = TransferConfig {
            root: dir.clone(),
            bind: "127.0.0.1".into(),
            port: 0,
            user: None,
            password: None,
        };
        let state = Arc::new(TransferState::new(dir.clone(), &cfg));
        let _ = put_file(
            State(state.clone()),
            HeaderMap::new(),
            AxumPath("Big.dmg".into()),
            Body::from("0123456789abcdef"),
        )
        .await;

        let mut rh = HeaderMap::new();
        rh.insert(header::RANGE, HeaderValue::from_static("bytes=4-9"));
        let part = get_file(State(state.clone()), rh, AxumPath("Big.dmg".into())).await;
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            part.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 4-9/16"
        );
        let etag = part.headers().get(header::ETAG).unwrap().clone();
        let body = to_bytes(part.into_body(), 64).await.unwrap();
        assert_eq!(&body[..], b"456789");

        let mut bad_rh = HeaderMap::new();
        bad_rh.insert(header::RANGE, HeaderValue::from_static("bytes=99-120"));
        let bad = get_file(State(state.clone()), bad_rh, AxumPath("Big.dmg".into())).await;
        assert_eq!(bad.status(), StatusCode::RANGE_NOT_SATISFIABLE);

        let mut inm = HeaderMap::new();
        inm.insert(header::IF_NONE_MATCH, etag);
        let not_mod = get_file(State(state.clone()), inm, AxumPath("Big.dmg".into())).await;
        assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

        let hres = head_file(
            State(state.clone()),
            HeaderMap::new(),
            AxumPath("Big.dmg".into()),
        )
        .await;
        assert_eq!(hres.status(), StatusCode::OK);
        assert_eq!(hres.headers().get(header::CONTENT_LENGTH).unwrap(), "16");

        let mut ph1 = HeaderMap::new();
        ph1.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_static("bytes 0-3/8"),
        );
        let p1 = patch_file(
            State(state.clone()),
            ph1,
            AxumPath("Resumable.bin".into()),
            Body::from("abcd"),
        )
        .await;
        assert_eq!(p1.status(), StatusCode::PARTIAL_CONTENT);

        let mut ph2 = HeaderMap::new();
        ph2.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_static("bytes 4-7/8"),
        );
        let p2 = patch_file(
            State(state.clone()),
            ph2,
            AxumPath("Resumable.bin".into()),
            Body::from("efgh"),
        )
        .await;
        assert_eq!(p2.status(), StatusCode::OK);

        let res_get = get_file(
            State(state),
            HeaderMap::new(),
            AxumPath("Resumable.bin".into()),
        )
        .await;
        let full = to_bytes(res_get.into_body(), 64).await.unwrap();
        assert_eq!(&full[..], b"abcdefgh");

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
