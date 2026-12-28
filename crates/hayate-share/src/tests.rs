//! Integration-style tests driving the server over real HTTP/1.1 sockets.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use super::*;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("hayate-share-test-{}", random_hex(8)));
        std::fs::create_dir_all(&path).unwrap();
        let path = std::fs::canonicalize(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct TestServer {
    addr: SocketAddr,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_server(root: &Path, read_only: bool, auth: Option<(&str, &str)>) -> TestServer {
    let cfg = ShareConfig {
        root: root.to_path_buf(),
        bind: "127.0.0.1".into(),
        port: 0,
        read_only,
        user: auth.map(|(user, _)| user.to_owned()),
        password: auth.map(|(_, password)| password.to_owned()),
    };
    let root = prepare_root(&cfg.root).await.unwrap();
    let state = Arc::new(ShareState::new(root, &cfg));
    let app = router(state);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    TestServer { addr, handle }
}

fn write_file(path: &Path, data: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, data).unwrap();
}

fn read_file(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn request(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let has_length = headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-length"));
    if !body.is_empty() && !has_length {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    if !body.is_empty() {
        stream.write_all(body).await.unwrap();
    }
    stream.flush().await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .unwrap()
        .unwrap();
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> HttpResponse {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("response must contain header terminator");
    let head = std::str::from_utf8(&raw[..split]).unwrap();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .unwrap();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let mut body = raw[split + 4..].to_vec();
    if headers
        .get("transfer-encoding")
        .map(|value| value.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false)
    {
        body = decode_chunked(&body);
    }
    HttpResponse {
        status,
        headers,
        body,
    }
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|window| window == b"\r\n") {
        let size_line = std::str::from_utf8(&data[..pos])
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("0");
        let size = usize::from_str_radix(size_line.trim(), 16).unwrap_or(0);
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        let take = size.min(data.len());
        out.extend_from_slice(&data[..take]);
        data = &data[take..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

fn basic_auth(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

fn count_occurrences(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[tokio::test]
async fn options_advertises_webdav() {
    let dir = TempDir::new();
    let server = start_server(&dir.path, false, None).await;
    assert_ne!(server.addr.port(), 0);

    let resp = request(server.addr, "OPTIONS", "/", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("dav"), Some("1, 2"));
    assert_eq!(resp.header("ms-author-via"), Some("DAV"));
    let allow = resp.header("allow").unwrap();
    for method in [
        "OPTIONS", "GET", "HEAD", "PROPFIND", "PUT", "MKCOL", "DELETE", "COPY", "MOVE", "LOCK",
        "UNLOCK",
    ] {
        assert!(
            allow.contains(method),
            "Allow header missing {method}: {allow}"
        );
    }

    let resp = request(server.addr, "OPTIONS", "/anything", &[], b"").await;
    assert_eq!(resp.status, 200);
}

#[tokio::test]
async fn unknown_method_returns_405_with_allow() {
    let dir = TempDir::new();
    let server = start_server(&dir.path, false, None).await;
    for method in ["PROPPATCH", "POST", "PATCH"] {
        let resp = request(server.addr, method, "/", &[], b"").await;
        assert_eq!(resp.status, 405, "method {method}");
        let allow = resp.header("allow").expect("Allow header");
        assert!(allow.contains("PROPFIND"));
        assert!(allow.contains("PUT"));
    }
}

#[tokio::test]
async fn propfind_depth_0_and_1() {
    let dir = TempDir::new();
    write_file(&dir.path.join("file.txt"), b"hello");
    write_file(&dir.path.join("sub/nested.bin"), [0u8, 1, 2, 3]);
    write_file(&dir.path.join("hello world.txt"), b"space");
    write_file(&dir.path.join("a&b.txt"), b"amp");
    write_file(
        &dir.path.join(".wsm.part-0123456789abcdef0123456789abcdef"),
        b"partial",
    );
    let server = start_server(&dir.path, false, None).await;

    let depth0_body =
        br#"<?xml version="1.0"?><D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>"#;
    let resp = request(
        server.addr,
        "PROPFIND",
        "/",
        &[("Depth", "0"), ("Content-Type", "application/xml")],
        depth0_body,
    )
    .await;
    assert_eq!(resp.status, 207);
    let content_type = resp.header("content-type").unwrap();
    assert!(
        content_type.starts_with("application/xml"),
        "{content_type}"
    );
    let text = resp.text();
    assert!(text.contains("<D:multistatus"));
    assert!(text.contains("<D:response>"));
    assert!(text.contains("<D:href>/</D:href>"));
    assert!(text.contains("<D:collection/>"));
    assert_eq!(count_occurrences(&text, "<D:response>"), 1);
    assert!(!text.contains("file.txt"));

    let resp = request(server.addr, "PROPFIND", "/", &[("Depth", "1")], b"").await;
    assert_eq!(resp.status, 207);
    let text = resp.text();
    assert!(text.contains("<D:href>/</D:href>"));
    assert!(text.contains("<D:href>/file.txt</D:href>"));
    assert!(text.contains("<D:href>/sub/</D:href>"));
    assert!(text.contains("<D:href>/hello%20world.txt</D:href>"));
    assert!(text.contains("<D:href>/a&amp;b.txt</D:href>"));
    assert!(text.contains("<D:displayname>a&amp;b.txt</D:displayname>"));
    assert!(text.contains("<D:getlastmodified>"));
    assert!(text.contains("GMT</D:getlastmodified>"));
    assert!(text.contains("<D:getcontentlength>5</D:getcontentlength>"));
    assert!(text.contains("<D:getcontenttype>text/plain</D:getcontenttype>"));
    assert!(text.contains("<D:resourcetype><D:collection/></D:resourcetype>"));
    assert!(!text.contains("nested.bin"), "depth 1 must not recurse");
    assert!(!text.contains(".wsm.part-"));
    assert_eq!(count_occurrences(&text, "<D:response>"), 5);
    let resp = request(
        server.addr,
        "GET",
        "/.wsm.part-0123456789abcdef0123456789abcdef",
        &[],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);

    // Depth 1 on a subdirectory lists its direct children.
    let resp = request(server.addr, "PROPFIND", "/sub/", &[("Depth", "1")], b"").await;
    assert_eq!(resp.status, 207);
    let text = resp.text();
    assert!(text.contains("<D:href>/sub/</D:href>"));
    assert!(text.contains("<D:href>/sub/nested.bin</D:href>"));
    assert!(text.contains("<D:getcontentlength>4</D:getcontentlength>"));
    assert!(text.contains("<D:getcontenttype>application/octet-stream</D:getcontenttype>"));

    // Missing Depth header behaves as depth 1; "infinity" is clamped to 1.
    let resp = request(
        server.addr,
        "PROPFIND",
        "/sub/",
        &[("Depth", "infinity")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 207);
    assert!(resp.text().contains("/sub/nested.bin"));

    // A file target only reports itself.
    let resp = request(server.addr, "PROPFIND", "/file.txt", &[("Depth", "1")], b"").await;
    assert_eq!(resp.status, 207);
    let text = resp.text();
    assert!(text.contains("<D:href>/file.txt</D:href>"));
    assert!(!text.contains("<D:collection/>"));
    assert_eq!(count_occurrences(&text, "<D:response>"), 1);

    // Missing target.
    let resp = request(server.addr, "PROPFIND", "/nope", &[("Depth", "1")], b"").await;
    assert_eq!(resp.status, 404);
}

#[tokio::test]
async fn small_get_detects_truncation_before_returning_success() {
    let dir = TempDir::new();
    let path = dir.path.join("note.txt");
    write_file(&path, b"not yet truncated");
    let (file, meta) = handlers::open_regular(&path).await.unwrap();
    write_file(&path, b"short");
    let result = handlers::stream_file(file, &HeaderMap::new(), &meta, false).await;
    assert_eq!(
        result.unwrap_err().status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

#[tokio::test]
async fn put_get_head_roundtrip_and_binary() {
    let dir = TempDir::new();
    let server = start_server(&dir.path, false, None).await;

    let resp = request(server.addr, "PUT", "/hello.txt", &[], b"hello world").await;
    assert_eq!(resp.status, 201);
    assert_eq!(read_file(&dir.path.join("hello.txt")), b"hello world");

    let resp = request(server.addr, "GET", "/hello.txt", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"hello world");
    assert_eq!(resp.header("content-length"), Some("11"));
    assert_eq!(resp.header("content-type"), Some("text/plain"));
    assert!(resp.header("last-modified").unwrap().contains("GMT"));
    let original = resp.header("etag").unwrap();
    let listing = request(
        server.addr,
        "PROPFIND",
        "/hello.txt",
        &[("Depth", "0")],
        b"",
    )
    .await;
    assert!(listing.text().contains(&format!(
        "<D:getetag>{}</D:getetag>",
        crate::xml::escape_xml(original)
    )));
    for method in ["GET", "HEAD"] {
        let cached = request(
            server.addr,
            method,
            "/hello.txt",
            &[("If-None-Match", original), ("Range", "bytes=1-")],
            b"",
        )
        .await;
        assert_eq!(cached.status, 304);
        assert_eq!(cached.header("etag"), Some(original));
        assert!(cached.body.is_empty());
    }

    let resp = request(server.addr, "GET", "/hello.txt?download=1", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"hello world");

    let resp = request(server.addr, "HEAD", "/hello.txt", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert!(resp.body.is_empty());
    assert_eq!(resp.header("content-length"), Some("11"));
    assert_eq!(resp.header("content-type"), Some("text/plain"));
    assert!(resp.header("last-modified").is_some());
    assert_eq!(resp.header("etag"), Some(original));

    let replaced = request(server.addr, "PUT", "/hello.txt", &[], b"hello again").await;
    assert_eq!(replaced.status, 204);
    let changed = request(
        server.addr,
        "GET",
        "/hello.txt",
        &[("If-None-Match", original)],
        b"",
    )
    .await;
    assert_eq!(changed.status, 200);
    assert_ne!(changed.header("etag"), Some(original));
    assert_eq!(changed.body, b"hello again");

    // Overwrite via PUT returns 204.
    let resp = request(server.addr, "PUT", "/hello.txt", &[], b"bye").await;
    assert_eq!(resp.status, 204);
    assert_eq!(read_file(&dir.path.join("hello.txt")), b"bye");

    // PUT into a missing parent fails with 409 and does not create the parent.
    let resp = request(server.addr, "PUT", "/missing/child.txt", &[], b"x").await;
    assert_eq!(resp.status, 409);
    assert!(!dir.path.join("missing").exists());

    // Binary payload roundtrip.
    let binary: Vec<u8> = (0..=250u8)
        .cycle()
        .take(2 * crate::protocol::STREAM_CHUNK_BYTES + 13)
        .collect();
    let resp = request(server.addr, "MKCOL", "/bin", &[], b"").await;
    assert_eq!(resp.status, 201);
    let resp = request(server.addr, "PUT", "/bin/data.bin", &[], &binary).await;
    assert_eq!(resp.status, 201);
    assert_eq!(read_file(&dir.path.join("bin/data.bin")), binary);
    let resp = request(server.addr, "GET", "/bin/data.bin", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, binary);
    assert_eq!(
        resp.header("content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(
        resp.header("content-length"),
        Some(binary.len().to_string().as_str())
    );

    assert_eq!(resp.header("accept-ranges"), Some("bytes"));
    let resp = request(
        server.addr,
        "GET",
        "/bin/data.bin",
        &[("Range", "bytes=17-")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 206);
    assert_eq!(resp.body, binary[17..]);
    for length in [16384, 16385] {
        let range = format!("bytes=17-{}", 16 + length);
        let part = request(
            server.addr,
            "GET",
            "/bin/data.bin",
            &[("Range", &range)],
            b"",
        )
        .await;
        assert_eq!(part.status, 206);
        assert_eq!(part.body, binary[17..17 + length]);
    }
    let resp = request(
        server.addr,
        "GET",
        "/hello.txt",
        &[("Range", "bytes=-2")],
        b"",
    )
    .await;
    assert_eq!(resp.header("content-range"), Some("bytes 1-2/3"));
    assert_eq!(resp.body, b"ye");
    let resp = request(
        server.addr,
        "GET",
        "/hello.txt",
        &[("Range", "bytes=3-")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 416);
    assert_eq!(resp.header("content-range"), Some("bytes */3"));
    let resp = request(
        server.addr,
        "GET",
        "/hello.txt",
        &[("Range", "bytes=1-"), ("If-Range", "old")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"bye");

    // Collection targets are rejected for GET/HEAD/PUT.
    let resp = request(server.addr, "GET", "/bin", &[], b"").await;
    assert_eq!(resp.status, 405);
    let resp = request(server.addr, "HEAD", "/bin", &[], b"").await;
    assert_eq!(resp.status, 405);
    let resp = request(server.addr, "PUT", "/bin", &[], b"x").await;
    assert_eq!(resp.status, 405);

    // Missing file.
    let resp = request(server.addr, "GET", "/nope.txt", &[], b"").await;
    assert_eq!(resp.status, 404);
    let resp = request(server.addr, "HEAD", "/nope.txt", &[], b"").await;
    assert_eq!(resp.status, 404);

    // Empty PUT is allowed.
    let resp = request(server.addr, "PUT", "/empty.txt", &[], b"").await;
    assert_eq!(resp.status, 201);
    let resp = request(server.addr, "GET", "/empty.txt", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert!(resp.body.is_empty());
    assert_eq!(resp.header("content-length"), Some("0"));
}

#[tokio::test]
async fn mkcol_and_delete() {
    let dir = TempDir::new();
    let server = start_server(&dir.path, false, None).await;

    let resp = request(server.addr, "MKCOL", "/dir", &[], b"").await;
    assert_eq!(resp.status, 201);
    assert!(dir.path.join("dir").is_dir());

    let resp = request(server.addr, "MKCOL", "/dir", &[], b"").await;
    assert_eq!(resp.status, 405);

    let resp = request(server.addr, "MKCOL", "/dir/sub", &[], b"").await;
    assert_eq!(resp.status, 201);
    assert!(dir.path.join("dir/sub").is_dir());

    let resp = request(server.addr, "MKCOL", "/no/parent", &[], b"").await;
    assert_eq!(resp.status, 409);
    assert!(!dir.path.join("no").exists());

    let resp = request(server.addr, "PUT", "/dir/file.txt", &[], b"content").await;
    assert_eq!(resp.status, 201);
    let resp = request(server.addr, "PUT", "/dir/sub/inner.txt", &[], b"inner").await;
    assert_eq!(resp.status, 201);

    let resp = request(server.addr, "DELETE", "/dir/file.txt", &[], b"").await;
    assert_eq!(resp.status, 204);
    assert!(!dir.path.join("dir/file.txt").exists());

    let resp = request(server.addr, "DELETE", "/dir", &[], b"").await;
    assert_eq!(resp.status, 204);
    assert!(!dir.path.join("dir").exists());

    let resp = request(server.addr, "DELETE", "/dir", &[], b"").await;
    assert_eq!(resp.status, 404);

    let resp = request(server.addr, "DELETE", "/", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(dir.path.exists());
}

#[tokio::test]
async fn copy_and_move_semantics() {
    let dir = TempDir::new();
    write_file(&dir.path.join("src.txt"), b"source");
    write_file(&dir.path.join("dest.txt"), b"old");
    write_file(&dir.path.join("folder/a.txt"), b"A");
    write_file(&dir.path.join("folder/sub/b.txt"), b"B");
    std::fs::create_dir_all(dir.path.join("other")).unwrap();
    let server = start_server(&dir.path, false, None).await;
    let port = server.addr.port();

    // Basic COPY to a new path.
    let resp = request(
        server.addr,
        "COPY",
        "/src.txt",
        &[("Destination", "/copy.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert_eq!(read_file(&dir.path.join("copy.txt")), b"source");
    assert_eq!(read_file(&dir.path.join("src.txt")), b"source");

    // Absolute-URL Destination.
    let absolute_dest = format!("http://127.0.0.1:{port}/copy2.txt");
    let resp = request(
        server.addr,
        "COPY",
        "/src.txt",
        &[("Destination", &absolute_dest)],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert_eq!(read_file(&dir.path.join("copy2.txt")), b"source");

    // Overwrite: F with existing destination -> 412.
    let resp = request(
        server.addr,
        "COPY",
        "/src.txt",
        &[("Destination", "/dest.txt"), ("Overwrite", "F")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 412);
    assert_eq!(read_file(&dir.path.join("dest.txt")), b"old");

    // Default overwrite replaces the destination -> 204.
    let resp = request(
        server.addr,
        "COPY",
        "/src.txt",
        &[("Destination", "/dest.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 204);
    assert_eq!(read_file(&dir.path.join("dest.txt")), b"source");

    // Recursive directory copy.
    let resp = request(
        server.addr,
        "COPY",
        "/folder",
        &[("Destination", "/folder_copy")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert_eq!(read_file(&dir.path.join("folder_copy/a.txt")), b"A");
    assert_eq!(read_file(&dir.path.join("folder_copy/sub/b.txt")), b"B");

    // Depth 0 directory copy creates an empty directory.
    let resp = request(
        server.addr,
        "COPY",
        "/folder",
        &[("Destination", "/folder_depth0"), ("Depth", "0")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert!(dir.path.join("folder_depth0").is_dir());
    assert!(!dir.path.join("folder_depth0/a.txt").exists());

    // Missing source and missing destination parent.
    let resp = request(
        server.addr,
        "COPY",
        "/missing.txt",
        &[("Destination", "/x.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 404);
    let resp = request(
        server.addr,
        "COPY",
        "/src.txt",
        &[("Destination", "/missing/x.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 409);
    assert!(!dir.path.join("missing").exists());

    // Overlap / invalid destinations.
    let resp = request(
        server.addr,
        "COPY",
        "/folder",
        &[("Destination", "/folder/inside")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(!dir.path.join("folder/inside").exists());
    let resp = request(
        server.addr,
        "COPY",
        "/src.txt",
        &[("Destination", "/")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    let resp = request(
        server.addr,
        "COPY",
        "/src.txt",
        &[("Destination", "relative.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 400);

    // MOVE file to a new path.
    let resp = request(
        server.addr,
        "MOVE",
        "/src.txt",
        &[("Destination", "/moved.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert!(!dir.path.join("src.txt").exists());
    assert_eq!(read_file(&dir.path.join("moved.txt")), b"source");

    // MOVE with Overwrite: F onto existing -> 412, source untouched.
    let resp = request(
        server.addr,
        "MOVE",
        "/moved.txt",
        &[("Destination", "/dest.txt"), ("Overwrite", "F")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 412);
    assert!(dir.path.join("moved.txt").exists());
    assert_eq!(read_file(&dir.path.join("dest.txt")), b"source");

    // MOVE overwriting an existing file -> 204.
    let resp = request(
        server.addr,
        "MOVE",
        "/moved.txt",
        &[("Destination", "/dest.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 204);
    assert!(!dir.path.join("moved.txt").exists());
    assert_eq!(read_file(&dir.path.join("dest.txt")), b"source");

    // MOVE directory recursively.
    let resp = request(
        server.addr,
        "MOVE",
        "/folder_copy",
        &[("Destination", "/renamed_folder")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert!(!dir.path.join("folder_copy").exists());
    assert_eq!(read_file(&dir.path.join("renamed_folder/sub/b.txt")), b"B");

    let resp = request(
        server.addr,
        "MOVE",
        "/missing.txt",
        &[("Destination", "/x.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 404);
    let resp = request(
        server.addr,
        "MOVE",
        "/dest.txt",
        &[("Destination", "/missing/x.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 409);
    let resp = request(
        server.addr,
        "MOVE",
        "/",
        &[("Destination", "/root-move")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(!dir.path.join("root-move").exists());
    let resp = request(
        server.addr,
        "MOVE",
        "/dest.txt",
        &[("Destination", "/renamed_folder")],
        b"",
    )
    .await;
    // MOVE of a file over an existing directory with overwrite replaces it.
    assert_eq!(resp.status, 204);
    assert_eq!(read_file(&dir.path.join("renamed_folder")), b"source");
}

fn lock_body(owner: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype><D:owner><D:href>{owner}</D:href></D:owner></D:lockinfo>"
    )
    .into_bytes()
}

fn lock_token_from(resp: &HttpResponse) -> String {
    let raw = resp.header("lock-token").expect("Lock-Token header");
    assert!(raw.starts_with("<opaquelocktoken:"), "{raw}");
    assert!(raw.ends_with('>'), "{raw}");
    raw.trim_start_matches('<').trim_end_matches('>').to_owned()
}

#[tokio::test]
async fn lock_refresh_unlock_and_write_protection() {
    let dir = TempDir::new();
    write_file(&dir.path.join("locked.txt"), b"v1");
    let server = start_server(&dir.path, false, None).await;

    let resp = request(
        server.addr,
        "LOCK",
        "/locked.txt",
        &[("Content-Type", "application/xml")],
        &lock_body("alice &amp; bob"),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let token = lock_token_from(&resp);
    assert!(token.starts_with("opaquelocktoken:"));
    assert_eq!(resp.header("timeout"), Some("Second-3600"));
    assert!(resp
        .header("content-type")
        .unwrap()
        .starts_with("application/xml"));
    let text = resp.text();
    assert!(text.contains("<D:lockdiscovery>"));
    assert!(text.contains("<D:activelock>"));
    assert!(text.contains("<D:locktype><D:write/></D:locktype>"));
    assert!(text.contains("<D:lockscope><D:exclusive/></D:lockscope>"));
    assert!(text.contains("<D:depth>infinity</D:depth>"));
    assert!(text.contains("<D:owner>alice &amp; bob</D:owner>"));
    assert!(text.contains("<D:timeout>Second-3600</D:timeout>"));
    assert!(text.contains(&format!(
        "<D:locktoken><D:href>{token}</D:href></D:locktoken>"
    )));
    assert!(text.contains("<D:lockroot><D:href>/locked.txt</D:href></D:lockroot>"));

    // A second lock on the same path conflicts.
    let resp = request(
        server.addr,
        "LOCK",
        "/locked.txt",
        &[("Content-Type", "application/xml")],
        &lock_body("mallory"),
    )
    .await;
    assert_eq!(resp.status, 423);

    // Writes without the token are rejected.
    let resp = request(server.addr, "PUT", "/locked.txt", &[], b"hacked").await;
    assert_eq!(resp.status, 423);
    assert_eq!(read_file(&dir.path.join("locked.txt")), b"v1");
    let resp = request(server.addr, "DELETE", "/locked.txt", &[], b"").await;
    assert_eq!(resp.status, 423);
    assert!(dir.path.join("locked.txt").exists());

    // Writes with the token in an If header are accepted.
    let if_header = format!("(<{token}>)");
    let resp = request(
        server.addr,
        "PUT",
        "/locked.txt",
        &[("If", &if_header)],
        b"v2",
    )
    .await;
    assert_eq!(resp.status, 204);
    assert_eq!(read_file(&dir.path.join("locked.txt")), b"v2");

    // Refresh with an empty body and the token in If.
    let resp = request(
        server.addr,
        "LOCK",
        "/locked.txt",
        &[("If", &if_header)],
        b"",
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(lock_token_from(&resp), token);
    assert!(resp.text().contains("<D:lockdiscovery>"));

    // Refresh without a token fails and does not drop the lock.
    let resp = request(server.addr, "LOCK", "/locked.txt", &[], b"").await;
    assert_eq!(resp.status, 423);
    let resp = request(server.addr, "PUT", "/locked.txt", &[], b"hacked").await;
    assert_eq!(resp.status, 423);

    // UNLOCK with an unknown token -> 409; with the right token -> 204.
    let resp = request(
        server.addr,
        "UNLOCK",
        "/locked.txt",
        &[("Lock-Token", "<opaquelocktoken:deadbeef>")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 409);
    let resp = request(
        server.addr,
        "UNLOCK",
        "/locked.txt",
        &[("Lock-Token", &format!("<{token}>"))],
        b"",
    )
    .await;
    assert_eq!(resp.status, 204);

    // After unlocking, writes succeed and a fresh lock gets a new token.
    let resp = request(server.addr, "PUT", "/locked.txt", &[], b"v3").await;
    assert_eq!(resp.status, 204);
    let resp = request(
        server.addr,
        "LOCK",
        "/locked.txt",
        &[("Content-Type", "application/xml")],
        &lock_body("carol"),
    )
    .await;
    assert_eq!(resp.status, 200);
    let token2 = lock_token_from(&resp);
    assert_ne!(token, token2);
    let resp = request(
        server.addr,
        "UNLOCK",
        "/locked.txt",
        &[("Lock-Token", &format!("<{token2}>"))],
        b"",
    )
    .await;
    assert_eq!(resp.status, 204);
    let resp = request(server.addr, "DELETE", "/locked.txt", &[], b"").await;
    assert_eq!(resp.status, 204);
}

#[tokio::test]
async fn locks_protect_descendants_and_ancestors() {
    let dir = TempDir::new();
    write_file(&dir.path.join("dir/file.txt"), b"data");
    let server = start_server(&dir.path, false, None).await;

    // Lock a collection.
    let resp = request(
        server.addr,
        "LOCK",
        "/dir",
        &[("Content-Type", "application/xml")],
        &lock_body("owner"),
    )
    .await;
    assert_eq!(resp.status, 200);
    let dir_token = lock_token_from(&resp);
    assert!(resp
        .text()
        .contains("<D:lockroot><D:href>/dir</D:href></D:lockroot>"));

    // Locking a descendant conflicts.
    let resp = request(
        server.addr,
        "LOCK",
        "/dir/file.txt",
        &[("Content-Type", "application/xml")],
        &lock_body("other"),
    )
    .await;
    assert_eq!(resp.status, 423);
    let resp = request(
        server.addr,
        "LOCK",
        "/dir/new.txt",
        &[("Content-Type", "application/xml")],
        &lock_body("other"),
    )
    .await;
    assert_eq!(resp.status, 423);

    // Writes to descendants need the collection's token.
    let resp = request(server.addr, "PUT", "/dir/file.txt", &[], b"nope").await;
    assert_eq!(resp.status, 423);
    let resp = request(server.addr, "MKCOL", "/dir/sub", &[], b"").await;
    assert_eq!(resp.status, 423);
    let resp = request(server.addr, "DELETE", "/dir/file.txt", &[], b"").await;
    assert_eq!(resp.status, 423);
    let if_header = format!("(<{dir_token}>)");
    let resp = request(
        server.addr,
        "PUT",
        "/dir/file.txt",
        &[("If", &if_header)],
        b"updated",
    )
    .await;
    assert_eq!(resp.status, 204);
    let resp = request(server.addr, "MKCOL", "/dir/sub", &[("If", &if_header)], b"").await;
    assert_eq!(resp.status, 201);
    let resp = request(
        server.addr,
        "UNLOCK",
        "/dir",
        &[("Lock-Token", &format!("<{dir_token}>"))],
        b"",
    )
    .await;
    assert_eq!(resp.status, 204);

    // Writes now succeed without a token.
    let resp = request(server.addr, "PUT", "/dir/file.txt", &[], b"free").await;
    assert_eq!(resp.status, 204);

    // Lock a descendant, then an ancestor lock conflicts with it.
    let resp = request(
        server.addr,
        "LOCK",
        "/dir/sub",
        &[("Content-Type", "application/xml")],
        &lock_body("nested"),
    )
    .await;
    assert_eq!(resp.status, 200);
    let sub_token = lock_token_from(&resp);
    let resp = request(
        server.addr,
        "LOCK",
        "/dir",
        &[("Content-Type", "application/xml")],
        &lock_body("ancestor"),
    )
    .await;
    assert_eq!(resp.status, 423);
    let resp = request(
        server.addr,
        "LOCK",
        "/",
        &[("Content-Type", "application/xml")],
        &lock_body("root"),
    )
    .await;
    assert_eq!(resp.status, 423);
    let resp = request(
        server.addr,
        "UNLOCK",
        "/dir/sub",
        &[("Lock-Token", &format!("<{sub_token}>"))],
        b"",
    )
    .await;
    assert_eq!(resp.status, 204);
}

#[tokio::test]
async fn basic_auth_is_enforced_and_credentials_work() {
    let dir = TempDir::new();
    let server = start_server(&dir.path, false, Some(("alice", "s3cret"))).await;

    let resp = request(server.addr, "OPTIONS", "/", &[], b"").await;
    assert_eq!(resp.status, 401);
    assert_eq!(
        resp.header("www-authenticate"),
        Some("Basic realm=\"Hayate\"")
    );
    assert!(!resp.body.is_empty());

    let resp = request(server.addr, "PUT", "/denied.txt", &[], b"x").await;
    assert_eq!(resp.status, 401);
    assert!(!dir.path.join("denied.txt").exists());

    let wrong_password = basic_auth("alice", "wrong");
    let resp = request(
        server.addr,
        "GET",
        "/",
        &[("Authorization", &wrong_password)],
        b"",
    )
    .await;
    assert_eq!(resp.status, 401);

    let wrong_user = basic_auth("bob", "s3cret");
    let resp = request(
        server.addr,
        "GET",
        "/",
        &[("Authorization", &wrong_user)],
        b"",
    )
    .await;
    assert_eq!(resp.status, 401);

    let garbage = "Basic !!!not-base64!!!";
    let resp = request(
        server.addr,
        "OPTIONS",
        "/",
        &[("Authorization", garbage)],
        b"",
    )
    .await;
    assert_eq!(resp.status, 401);

    let good = basic_auth("alice", "s3cret");
    let auth = [("Authorization", good.as_str())];
    let resp = request(server.addr, "OPTIONS", "/", &auth, b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("dav"), Some("1, 2"));

    let resp = request(server.addr, "PUT", "/auth.txt", &auth, b"secret data").await;
    assert_eq!(resp.status, 201);
    let resp = request(server.addr, "GET", "/auth.txt", &auth, b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"secret data");
    let resp = request(
        server.addr,
        "PROPFIND",
        "/",
        &[auth[0], ("Depth", "1")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 207);
    assert!(resp.text().contains("/auth.txt"));
    let resp = request(server.addr, "DELETE", "/auth.txt", &auth, b"").await;
    assert_eq!(resp.status, 204);

    // Lowercase auth scheme is accepted.
    let lower = format!("basic {}", good.trim_start_matches("Basic "));
    let resp = request(server.addr, "GET", "/", &[("Authorization", &lower)], b"").await;
    // GET on a collection is 405, proving auth passed and reached the handler.
    assert_eq!(resp.status, 405);
}

#[tokio::test]
async fn auth_with_only_user_configured_requires_auth() {
    let dir = TempDir::new();
    write_file(&dir.path.join("a.txt"), b"a");
    let server = start_server(&dir.path, false, Some(("bob", ""))).await;

    let resp = request(server.addr, "GET", "/a.txt", &[], b"").await;
    assert_eq!(resp.status, 401);
    let good = basic_auth("bob", "");
    let resp = request(
        server.addr,
        "GET",
        "/a.txt",
        &[("Authorization", &good)],
        b"",
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"a");
}

#[tokio::test]
async fn read_only_rejects_mutations_but_allows_reads_and_copy() {
    let dir = TempDir::new();
    write_file(&dir.path.join("ro.txt"), b"read only");
    write_file(&dir.path.join("dir/inner.txt"), b"inner");
    let server = start_server(&dir.path, true, None).await;

    let resp = request(server.addr, "GET", "/ro.txt", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"read only");
    let resp = request(server.addr, "PROPFIND", "/", &[("Depth", "1")], b"").await;
    assert_eq!(resp.status, 207);

    let resp = request(server.addr, "PUT", "/new.txt", &[], b"x").await;
    assert_eq!(resp.status, 403);
    assert!(!dir.path.join("new.txt").exists());
    let resp = request(server.addr, "PUT", "/ro.txt", &[], b"changed").await;
    assert_eq!(resp.status, 403);
    assert_eq!(read_file(&dir.path.join("ro.txt")), b"read only");
    let resp = request(server.addr, "MKCOL", "/newdir", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(!dir.path.join("newdir").exists());
    let resp = request(server.addr, "DELETE", "/ro.txt", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(dir.path.join("ro.txt").exists());
    let resp = request(
        server.addr,
        "MOVE",
        "/ro.txt",
        &[("Destination", "/moved.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(dir.path.join("ro.txt").exists());
    assert!(!dir.path.join("moved.txt").exists());

    // COPY stays allowed in read-only mode (it only reads the source).
    let resp = request(
        server.addr,
        "COPY",
        "/ro.txt",
        &[("Destination", "/copy.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert_eq!(read_file(&dir.path.join("copy.txt")), b"read only");
    let resp = request(
        server.addr,
        "COPY",
        "/dir",
        &[("Destination", "/dir_copy")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert_eq!(read_file(&dir.path.join("dir_copy/inner.txt")), b"inner");
}

#[tokio::test]
async fn traversal_attempts_are_rejected() {
    let base = TempDir::new();
    let root = base.path.join("root");
    let secret_path = base.path.join("secret.txt");
    std::fs::create_dir_all(&root).unwrap();
    write_file(&secret_path, b"TOPSECRET");
    write_file(&root.join("inside.txt"), b"inside");
    let server = start_server(&root, false, None).await;

    for target in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/%2e%2e%2fsecret.txt",
        "/%2E%2E/secret.txt",
        "/..%2fsecret.txt",
        "/sub/../../secret.txt",
        "/%2e%2e%2f%2e%2e%2fsecret.txt",
    ] {
        let resp = request(server.addr, "GET", target, &[], b"").await;
        assert_eq!(resp.status, 403, "GET {target}");
        assert!(
            !resp.text().contains("TOPSECRET"),
            "GET {target} leaked secret"
        );
    }

    for target in ["/../evil.txt", "/%2e%2e/evil.txt", "/%2e%2e%2fevil.txt"] {
        let resp = request(server.addr, "PUT", target, &[], b"evil").await;
        assert_eq!(resp.status, 403, "PUT {target}");
        assert!(!base.path.join("evil.txt").exists(), "PUT {target} escaped");
        assert!(!base.path.join("root/evil.txt").exists());
    }

    let resp = request(server.addr, "MKCOL", "/../evil_dir", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(!base.path.join("evil_dir").exists());
    let resp = request(server.addr, "MKCOL", "/%2e%2e/evil_dir2", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(!base.path.join("evil_dir2").exists());

    let resp = request(server.addr, "DELETE", "/../secret.txt", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert_eq!(read_file(&secret_path), b"TOPSECRET");

    for destination in [
        "/%2e%2e/copied.txt",
        "/../copied.txt",
        "/..%2fcopied.txt",
        "http://127.0.0.1:8080/%2e%2e/copied_url.txt",
        "http://127.0.0.1:8080/../copied_url2.txt",
    ] {
        let resp = request(
            server.addr,
            "COPY",
            "/inside.txt",
            &[("Destination", destination)],
            b"",
        )
        .await;
        assert_eq!(resp.status, 403, "COPY dest {destination}");
        assert!(!base.path.join("copied.txt").exists());
        assert!(!base.path.join("copied_url.txt").exists());
        assert!(!base.path.join("copied_url2.txt").exists());
    }

    let resp = request(
        server.addr,
        "MOVE",
        "/inside.txt",
        &[("Destination", "/..%2fsecret.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(root.join("inside.txt").exists());
    assert_eq!(read_file(&secret_path), b"TOPSECRET");
    let resp = request(
        server.addr,
        "MOVE",
        "/inside.txt",
        &[("Destination", "/../moved.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(root.join("inside.txt").exists());
    assert!(!base.path.join("moved.txt").exists());

    // Destination outside via URL but resolving back inside the root is allowed.
    let resp = request(
        server.addr,
        "COPY",
        "/inside.txt",
        &[("Destination", "http://127.0.0.1:8080/copied_inside.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 201);
    assert_eq!(read_file(&root.join("copied_inside.txt")), b"inside");

    // NUL bytes.
    let resp = request(server.addr, "GET", "/inside%00.txt", &[], b"").await;
    assert_eq!(resp.status, 400);
    let resp = request(server.addr, "PUT", "/bad%00name.txt", &[], b"x").await;
    assert_eq!(resp.status, 400);
    assert!(!root.join("bad").exists());

    // Backslash is an ordinary filename character on Linux, never a separator.
    let resp = request(server.addr, "GET", "/..%5csecret.txt", &[], b"").await;
    assert!(resp.status == 404 || resp.status == 403);
    assert!(!resp.text().contains("TOPSECRET"));
    let resp = request(server.addr, "PUT", "/safe%5cname.txt", &[], b"x").await;
    assert_eq!(resp.status, 201);
    assert!(root.join("safe\\name.txt").is_file());
    assert!(!base.path.join("safe\\name.txt").exists());

    // Encoded slashes and duplicate slashes stay within the root.
    let resp = request(
        server.addr,
        "GET",
        "/inside.txt?next=/../secret.txt",
        &[],
        b"",
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"inside");
    let resp = request(server.addr, "GET", "//inside.txt", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"inside");
    let resp = request(server.addr, "GET", "/./inside.txt", &[], b"").await;
    assert_eq!(resp.status, 200);

    // Malformed percent sequences are treated as literal names (404, never an escape);
    // invalid UTF-8 after decoding is rejected.
    let resp = request(server.addr, "GET", "/%zz", &[], b"").await;
    assert_eq!(resp.status, 404);
    let resp = request(server.addr, "GET", "/%ff%fe", &[], b"").await;
    assert_eq!(resp.status, 400);
}

#[tokio::test]
async fn escaping_symlinks_are_never_served_or_written() {
    use std::os::unix::fs::symlink;

    let base = TempDir::new();
    let root = base.path.join("root");
    let outside_dir = base.path.join("outside");
    let secret_path = base.path.join("secret.txt");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    write_file(&secret_path, b"TOPSECRET");
    write_file(&outside_dir.join("leak.txt"), b"OUTSIDE");
    write_file(&root.join("inside.txt"), b"inside");

    symlink(&secret_path, root.join("link_out.txt")).unwrap();
    symlink(&outside_dir, root.join("link_out_dir")).unwrap();
    symlink(root.join("inside.txt"), root.join("link_in.txt")).unwrap();
    let server = start_server(&root, false, None).await;

    let resp = request(server.addr, "GET", "/link_out.txt", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(!resp.text().contains("TOPSECRET"));
    let resp = request(server.addr, "GET", "/link_out_dir/leak.txt", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(!resp.text().contains("OUTSIDE"));
    let resp = request(server.addr, "GET", "/link_out_dir", &[], b"").await;
    assert_eq!(resp.status, 403);

    // PROPFIND on an escaping target fails; listings skip escaping entries.
    let resp = request(
        server.addr,
        "PROPFIND",
        "/link_out.txt",
        &[("Depth", "0")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    let resp = request(
        server.addr,
        "PROPFIND",
        "/link_out_dir",
        &[("Depth", "0")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    let resp = request(server.addr, "PROPFIND", "/", &[("Depth", "1")], b"").await;
    assert_eq!(resp.status, 207);
    let text = resp.text();
    assert!(text.contains("/inside.txt"));
    assert!(text.contains("/link_in.txt"));
    assert!(!text.contains("link_out"));

    // PUT through an escaping file symlink or directory symlink is rejected.
    let resp = request(server.addr, "PUT", "/link_out.txt", &[], b"pwned").await;
    assert_eq!(resp.status, 403);
    assert_eq!(read_file(&secret_path), b"TOPSECRET");
    let resp = request(server.addr, "PUT", "/link_out_dir/new.txt", &[], b"pwned").await;
    assert_eq!(resp.status, 403);
    assert!(!outside_dir.join("new.txt").exists());
    let resp = request(server.addr, "MKCOL", "/link_out_dir/newdir", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(!outside_dir.join("newdir").exists());

    // DELETE refuses escaping symlinks.
    let resp = request(server.addr, "DELETE", "/link_out.txt", &[], b"").await;
    assert_eq!(resp.status, 403);
    assert!(root.join("link_out.txt").symlink_metadata().is_ok());
    assert_eq!(read_file(&secret_path), b"TOPSECRET");

    // COPY cannot read an escaping source or write through an escaping dest.
    let resp = request(
        server.addr,
        "COPY",
        "/link_out.txt",
        &[("Destination", "/leak_copy.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(!root.join("leak_copy.txt").exists());
    let resp = request(
        server.addr,
        "COPY",
        "/link_out_dir",
        &[("Destination", "/leak_dir_copy")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(!root.join("leak_dir_copy").exists());
    let resp = request(
        server.addr,
        "COPY",
        "/inside.txt",
        &[("Destination", "/link_out_dir/x.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(!outside_dir.join("x.txt").exists());
    let resp = request(
        server.addr,
        "COPY",
        "/inside.txt",
        &[("Destination", "/link_out.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert_eq!(read_file(&secret_path), b"TOPSECRET");

    // MOVE of an escaping symlink is refused.
    let resp = request(
        server.addr,
        "MOVE",
        "/link_out.txt",
        &[("Destination", "/moved_link.txt")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 403);
    assert!(root.join("link_out.txt").symlink_metadata().is_ok());
    assert!(!root.join("moved_link.txt").exists());

    // A symlink that stays inside the root is still readable.
    let resp = request(server.addr, "GET", "/link_in.txt", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"inside");
}
