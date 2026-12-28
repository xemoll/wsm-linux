//! Dedicated streaming HTTP transfer server for moving apps & files between
//! the macOS guest (`http://10.0.2.2:<port>/`) and the Linux host.
//!
//! All uploads and downloads stream directly between the TCP socket and disk
//! (`tokio::fs::File` + `ReaderStream`), keeping process RAM flat even for
//! multi-gigabyte `.app.zip`, `.dmg`, or `.pkg` transfers.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::handlers::{map_io_error, open_regular, status_error, write_body};
use anyhow::Context;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::Router;
use percent_encoding::percent_decode_str;
use sha2::{Digest, Sha256};

use crate::protocol::{
    content_disposition_attachment, file_etag, is_temp_upload_name, mime_type_for,
    scan_transfer_dir, STAGING_PREFIX,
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
    if name.starts_with(STAGING_PREFIX)
        || is_temp_upload_name(name)
        || name.chars().any(|c| c.is_control())
    {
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
    let Ok(Ok(entries)) = tokio::task::spawn_blocking(move || scan_transfer_dir(&state.root)).await
    else {
        return status_error(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let mut json = String::from("{\"files\":[");
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            "{{\"name\":{},\"size\":{},\"modified\":{}}}",
            json_escape(&entry.name),
            entry.size,
            entry.modified_unix
        ));
    }
    json.push_str("]}");

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(json))
        .unwrap()
}

async fn target_version(path: &Path) -> Result<String, Response> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_file() => Ok(file_etag(&meta)),
        Ok(_) => Err(status_error(StatusCode::CONFLICT)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(map_io_error(&err)),
    }
}

static PUBLISH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn stream_body_to_file(
    path: PathBuf,
    body: Body,
    headers: &HeaderMap,
    range: Option<(u64, u64, u64)>,
) -> Result<u64, Response> {
    let length = headers
        .get(header::CONTENT_LENGTH)
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
                .ok_or_else(|| status_error(StatusCode::BAD_REQUEST))
        })
        .transpose()?;
    if let (Some(len), Some((start, end, _))) = (length, range) {
        if len != end - start + 1 {
            return Err(status_error(StatusCode::BAD_REQUEST));
        }
    }
    let (_guard, cancelled) = tokio::sync::oneshot::channel();
    tokio::spawn(async move { receive(&path, body, length, range, cancelled).await })
        .await
        .map_err(|_| status_error(StatusCode::INTERNAL_SERVER_ERROR))?
}

async fn receive(
    path: &Path,
    body: Body,
    length: Option<u64>,
    range: Option<(u64, u64, u64)>,
    cancelled: tokio::sync::oneshot::Receiver<()>,
) -> Result<u64, Response> {
    let version = target_version(path).await?;
    let (tmp, start, expected, complete) = if let Some((start, end, total)) = range {
        let mut digest = Sha256::new();
        digest.update(path.file_name().unwrap_or_default().as_encoded_bytes());
        digest.update(total.to_le_bytes());
        digest.update(&version);
        (
            path.with_file_name(format!("{STAGING_PREFIX}{:x}", digest.finalize())),
            start,
            Some(end - start + 1),
            end + 1 == total,
        )
    } else {
        (
            path.with_file_name(format!("{STAGING_PREFIX}{}", crate::random_hex(16))),
            0,
            length,
            true,
        )
    };
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(start == 0)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&tmp)
        .await
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::AlreadyExists => {
                status_error(StatusCode::CONFLICT)
            }
            _ => map_io_error(&err),
        })?
        .into_std()
        .await;
    file.try_lock()
        .map_err(|_| status_error(StatusCode::CONFLICT))?;
    let mut file = tokio::fs::File::from_std(file);
    let meta = file.metadata().await.map_err(|err| map_io_error(&err))?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() != start || meta.mode() & 0o077 != 0 {
        return Err(status_error(StatusCode::CONFLICT));
    }
    let result = async {
        let written = tokio::select! {
            biased;
            _ = cancelled => return Err(status_error(StatusCode::BAD_REQUEST)),
            result = write_body(&mut file, body, start, expected) => result?,
        };
        if complete {
            let _commit = PUBLISH.lock().await;
            let current = tokio::fs::symlink_metadata(&tmp)
                .await
                .map_err(|err| map_io_error(&err))?;
            if current.ino() != meta.ino()
                || current.dev() != meta.dev()
                || current.nlink() != 1
                || current.len() != start + written
                || target_version(path).await? != version
            {
                return Err(status_error(StatusCode::CONFLICT));
            }
            tokio::fs::rename(&tmp, path)
                .await
                .map_err(|err| map_io_error(&err))?;
        }
        Ok(written)
    }
    .await;
    if result.is_err() {
        if start == 0 {
            if tokio::fs::symlink_metadata(&tmp)
                .await
                .is_ok_and(|current| current.ino() == meta.ino() && current.dev() == meta.dev())
            {
                let _ = tokio::fs::remove_file(&tmp).await;
            }
        } else {
            file.set_len(start)
                .await
                .map_err(|err| map_io_error(&err))?;
        }
    }
    result
}

async fn upload(name: String, path: PathBuf, body: Body, headers: &HeaderMap) -> Response {
    let bytes = match stream_body_to_file(path, body, headers, None).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let json = format!(
        "{{\"ok\":true,\"name\":{},\"bytes\":{bytes}}}",
        json_escape(&name)
    );
    (
        StatusCode::CREATED,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        json,
    )
        .into_response()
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
    upload(name, path, body, &headers).await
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
    upload(name, path, body, &headers).await
}

async fn get_file(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    AxumPath(raw_name): AxumPath<String>,
) -> Response {
    download(&state, &headers, &raw_name, false).await
}

async fn head_file(
    State(state): State<Arc<TransferState>>,
    headers: HeaderMap,
    AxumPath(raw_name): AxumPath<String>,
) -> Response {
    download(&state, &headers, &raw_name, true).await
}

async fn download(
    state: &TransferState,
    headers: &HeaderMap,
    raw_name: &str,
    head: bool,
) -> Response {
    if !authorized(state, headers) {
        return unauthorized();
    }
    let Some((name, path)) = safe_path(&state.root, raw_name) else {
        return (StatusCode::BAD_REQUEST, "invalid filename\n").into_response();
    };
    let Ok((file, meta)) = open_regular(&path).await else {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    };
    let mut response = match crate::handlers::stream_file(file, headers, &meta, head).await {
        Ok(response) => response,
        Err(response) => return response,
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime_type_for(&name)),
    );
    if let Ok(value) = HeaderValue::from_str(&content_disposition_attachment(&name)) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    response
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
    let _commit = PUBLISH.lock().await;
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
    let complete = end + 1 == total;
    let written = match stream_body_to_file(path, body, &headers, Some((start, end, total))).await {
        Ok(written) => written,
        Err(response) => return response,
    };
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
        assert_eq!(sanitize_filename(".wsm.part-test"), None);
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

        for declared in ["2", "8", "invalid"] {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static(declared));
            let response = put_file(
                State(state.clone()),
                headers,
                AxumPath("test-app.zip".into()),
                Body::from("short"),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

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
    async fn cancelled_patch_can_be_retried_and_never_replaces_a_newer_put() {
        use futures_util::StreamExt;
        use tokio::sync::oneshot;
        let root = std::env::temp_dir().join(format!("hayate-cancel-{}", crate::random_hex(6)));
        std::fs::create_dir(&root).unwrap();
        let cfg = TransferConfig {
            root: root.clone(),
            bind: "127.0.0.1".into(),
            port: 0,
            user: None,
            password: None,
        };
        let state = Arc::new(TransferState::new(root.clone(), &cfg));
        let target = root.join("movie.bin");
        std::fs::write(&target, b"original").unwrap();
        let send = |range: &'static str, body| {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_RANGE, HeaderValue::from_static(range));
            patch_file(
                State(state.clone()),
                headers,
                AxumPath("movie.bin".into()),
                body,
            )
        };
        assert_eq!(
            send("bytes 0-3/524292", Body::from("abcd")).await.status(),
            StatusCode::PARTIAL_CONTENT
        );
        let stalled = || {
            let (ready, started) = oneshot::channel();
            let (resume, resumed) = oneshot::channel();
            let data =
                futures_util::stream::once(async { Ok::<_, std::io::Error>(vec![1u8; 262144]) })
                    .chain(futures_util::stream::once(async move {
                        let _ = ready.send(());
                        let _ = resumed.await;
                        Ok(vec![2u8; 262144])
                    }));
            (
                tokio::spawn(send("bytes 4-524291/524292", Body::from_stream(data))),
                started,
                resume,
            )
        };
        let (task, started, _hold) = stalled();
        started.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let pending = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .find(|entry| is_temp_upload_name(&entry.file_name().to_string_lossy()))
            .unwrap()
            .path();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                let file = std::fs::File::open(&pending).unwrap();
                if file.try_lock().is_ok() {
                    assert_eq!(file.metadata().unwrap().len(), 4);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        let (task, started, resume) = stalled();
        started.await.unwrap();
        let response = put_file(
            State(state.clone()),
            HeaderMap::new(),
            AxumPath("movie.bin".into()),
            Body::from("new"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        resume.send(()).unwrap();
        assert_eq!(task.await.unwrap().status(), StatusCode::CONFLICT);
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn sparse_upload_keeps_offsets_across_chunks_and_resume() {
        let root = std::env::temp_dir().join(format!("wsm-sparse-{}", crate::random_hex(6)));
        std::fs::create_dir(&root).unwrap();
        let target = root.join("disk.img");
        let gap = 1 << 20;
        let mut expected = vec![0u8; 3 * gap + 5];
        expected[gap..gap + 4].copy_from_slice(b"data");
        expected[2 * gap + 4] = 42;
        let total = expected.len() as u64;
        let split = 2 * gap as u64 + 4;
        let headers = HeaderMap::new();
        for (start, end) in [(0, split), (split, total)] {
            let body = Body::from(expected[start as usize..end as usize].to_vec());
            let range = Some((start, end - 1, total));
            let count = stream_body_to_file(target.clone(), body, &headers, range)
                .await
                .unwrap();
            assert_eq!(count, end - start);
            assert_eq!(target.exists(), end == total);
        }
        assert_eq!(std::fs::read(&target).unwrap(), expected);
        let control = std::fs::File::create(root.join("control")).unwrap();
        control.set_len(total).unwrap();
        if control.metadata().unwrap().blocks() == 0 {
            assert!(target.metadata().unwrap().blocks() * 512 < total / 2);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn failed_chunks_never_publish_or_damage_an_existing_file() {
        let root = std::env::temp_dir().join(format!("hayate-chunks-{}", crate::random_hex(6)));
        tokio::fs::create_dir_all(&root).await.unwrap();
        let config = TransferConfig {
            root: root.clone(),
            bind: "127.0.0.1".into(),
            port: 0,
            user: None,
            password: None,
        };
        let state = Arc::new(TransferState::new(root.clone(), &config));
        let target = root.join("app.zip");
        tokio::fs::write(&target, b"old contents").await.unwrap();
        let send = |range: &'static str, body: Body| {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_RANGE, HeaderValue::from_static(range));
            patch_file(
                State(state.clone()),
                headers,
                AxumPath("app.zip".into()),
                body,
            )
        };
        for (range, data, status) in [
            ("bytes 4-7/8", "efgh", StatusCode::CONFLICT),
            ("bytes 0-3/8", "abc", StatusCode::BAD_REQUEST),
            ("bytes 0-3/8", "abcd", StatusCode::PARTIAL_CONTENT),
            ("bytes 0-3/8", "zzzz", StatusCode::CONFLICT),
            ("bytes 4-7/9", "efgh", StatusCode::CONFLICT),
            ("bytes 5-7/8", "fgh", StatusCode::CONFLICT),
            ("bytes 4-7/8", "efg", StatusCode::BAD_REQUEST),
            ("bytes 4-7/8", "efghi", StatusCode::BAD_REQUEST),
        ] {
            assert_eq!(send(range, Body::from(data)).await.status(), status);
            assert_eq!(tokio::fs::read(&target).await.unwrap(), b"old contents");
        }
        let parts =
            futures_util::stream::iter([Ok("efgh"), Err(std::io::Error::other("interrupted"))]);
        assert_eq!(
            send("bytes 4-7/8", Body::from_stream(parts)).await.status(),
            StatusCode::BAD_REQUEST
        );
        let pending = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .find(|entry| is_temp_upload_name(&entry.file_name().to_string_lossy()))
            .unwrap();
        let lock = std::fs::File::open(pending.path()).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(
            send("bytes 4-7/8", Body::from("efgh")).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            crate::protocol::cleanup_stale_temp_files(&root, std::time::Duration::ZERO).unwrap(),
            0
        );
        drop(lock);
        assert_eq!(
            send("bytes 4-7/8", Body::from("efgh")).await.status(),
            StatusCode::OK
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"abcdefgh");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let link = root.join("alias");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let response = get_file(State(state), HeaderMap::new(), AxumPath("alias".into())).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        tokio::fs::remove_dir_all(&root).await.unwrap();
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
