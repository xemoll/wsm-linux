//! Small HTTP helper built on the system `curl` binary. Apple's recovery
//! endpoints are plain HTTP and GitHub/OVMF assets are plain static files, so
//! shelling out to curl avoids shipping a TLS stack while keeping redirects,
//! retries and streaming downloads.

use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct HttpResult {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResult {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub trait Http {
    fn request(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        post_body: Option<&str>,
    ) -> Result<HttpResult>;
    fn download(&self, url: &str, headers: &[(&str, &str)], dest: &Path) -> Result<u64>;
    fn download_image(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        partial: &Path,
        _expected: u64,
    ) -> Result<u64> {
        self.download(url, headers, partial)
    }
}

/// Locate a tool: `$HAYATE_<NAME>` override, then `$PATH`.
pub fn find_tool(name: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &std::path::PathBuf| {
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    let env_key = format!("HAYATE_{}", name.to_uppercase().replace('-', "_"));
    if let Some(p) = std::env::var_os(&env_key) {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return executable(&p).then_some(p);
        }
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|d| d.join(name))
        .find(executable)
}

fn curl_bin() -> Result<std::path::PathBuf> {
    find_tool("curl").context("curl is required for downloads (install curl)")
}

/// Parse the output of `curl -i` (single response, no redirects): returns
/// status, headers and body. Multiple header blocks (e.g. 100 Continue) are
/// skipped, keeping the last one before the body.
#[allow(clippy::type_complexity)]
pub fn parse_http_response(raw: &[u8]) -> Result<HttpResult> {
    let mut rest = raw;
    let mut last: Option<(u16, Vec<(String, String)>, usize)> = None;
    loop {
        // Find end of header block: \r\n\r\n or \n\n.
        let crlf = rest
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| (i, 4));
        let lf = rest.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2));
        let sep = match (crlf, lf) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some((idx, sep_len)) = sep else {
            break;
        };
        let head = &rest[..idx];
        let text = String::from_utf8_lossy(head);
        let mut lines = text.lines();
        let status_line = lines.next().unwrap_or("").trim();
        let mut parts = status_line.split_whitespace();
        let version = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/") {
            if last.is_none() {
                bail!("unexpected HTTP response: {status_line}");
            }
            break;
        }
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .with_context(|| format!("bad HTTP status line: {status_line}"))?;
        let mut headers = Vec::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        let consumed = idx + sep_len;
        last = Some((status, headers, consumed));
        rest = &rest[consumed..];
        // 1xx interim responses are followed by another header block.
        if (100..200).contains(&status) {
            continue;
        }
        return Ok(HttpResult {
            status,
            headers: last.take().map(|(_, h, _)| h).unwrap_or_default(),
            body: rest.to_vec(),
        });
    }
    if let Some((status, headers, consumed)) = last {
        return Ok(HttpResult {
            status,
            headers,
            body: rest[consumed.min(rest.len())..].to_vec(),
        });
    }
    bail!("empty or malformed HTTP response")
}

pub fn parse_set_cookie_session(res: &HttpResult) -> Option<String> {
    for (k, v) in &res.headers {
        if k.eq_ignore_ascii_case("set-cookie") {
            for part in v.split(';') {
                let cookie = part.trim();
                if cookie.starts_with("session=") {
                    return Some(cookie.to_string());
                }
            }
        }
    }
    None
}

fn build_curl_cmd(url: &str, headers: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(curl_bin().unwrap_or_else(|_| "curl".into()));
    cmd.env_remove("WSM_OSK").args([
        "-q",
        "--globoff",
        "--proto",
        "=http,https",
        "--connect-timeout",
        "20",
    ]);
    cmd.arg("-A").arg("InternetRecovery/1.0");
    for (k, v) in headers {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    cmd.arg("--url").arg(url);
    cmd
}

pub struct CurlHttp;

pub(crate) struct PendingFile(pub std::path::PathBuf);

impl PendingFile {
    pub fn new(dest: &Path) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = dest.with_file_name(format!(".wsm-{:032x}.part", rand::random::<u128>()));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        Ok(Self(path))
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Http for CurlHttp {
    fn request(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        post_body: Option<&str>,
    ) -> Result<HttpResult> {
        let mut cmd = build_curl_cmd(url, headers);
        cmd.args(["-sS", "--max-time", "60", "-i"]);
        if post_body.is_some() {
            cmd.arg("--data-binary").arg("@-");
        }
        cmd.stdin(if post_body.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().context("failed to start curl")?;
        if let Some(body) = post_body {
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(body.as_bytes())
                    .context("failed to send request body")?;
            }
        }
        let out = child.wait_with_output().context("curl failed")?;
        if !out.status.success() {
            bail!(
                "curl request to {} failed: {}",
                host_of(url),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let res = parse_http_response(&out.stdout)?;
        if !(200..300).contains(&res.status) {
            bail!("HTTP {} from {}", res.status, host_of(url));
        }
        Ok(res)
    }

    fn download(&self, url: &str, headers: &[(&str, &str)], dest: &Path) -> Result<u64> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let pending = PendingFile::new(dest)?;
        let size = curl_transfer(url, headers, &pending.0, None, false)?;
        std::fs::rename(&pending.0, dest)
            .with_context(|| format!("cannot move download into {}", dest.display()))?;
        Ok(size)
    }

    fn download_image(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        partial: &Path,
        expected: u64,
    ) -> Result<u64> {
        let resume = partial.metadata()?.len() > 0;
        curl_transfer(url, headers, partial, Some(expected), resume)
    }
}

fn curl_transfer(
    url: &str,
    headers: &[(&str, &str)],
    tmp: &Path,
    expected: Option<u64>,
    resume: bool,
) -> Result<u64> {
    let mut cmd = build_curl_cmd(url, headers);
    if resume {
        cmd.args(["--continue-at", "-"]);
    }
    if let Some(limit) = expected {
        cmd.arg("--max-filesize").arg(limit.to_string());
    }
    let redirects = if url.starts_with("https://") {
        "=https"
    } else {
        "=http,https"
    };
    cmd.args([
        "--proto-redir",
        redirects,
        "--speed-limit",
        "1",
        "--speed-time",
        "60",
        "--max-redirs",
        "8",
        "--write-out",
        "%{http_code}",
    ]);
    cmd.arg("-f")
        .arg("-L")
        .arg("--retry")
        .arg("3")
        .arg("--retry-delay")
        .arg("2");
    cmd.arg("-o").arg(tmp);
    let tty = unsafe { libc::isatty(libc::STDERR_FILENO) } == 1;
    if tty {
        cmd.arg("--progress-bar");
        cmd.stderr(Stdio::inherit());
    } else {
        cmd.arg("-sS").stderr(Stdio::piped());
    }
    let out = cmd.output().context("failed to start curl")?;
    if resume && (out.status.code() == Some(33) || out.stdout == b"416" || out.stdout == b"200") {
        return curl_transfer(url, headers, tmp, expected, false);
    }
    let status = if resume { b"206" } else { b"200" };
    if !out.status.success() || out.stdout != status {
        bail!(
            "download from {} failed (HTTP {}, {}): {}",
            host_of(url),
            String::from_utf8_lossy(&out.stdout),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let size = std::fs::metadata(tmp)
        .with_context(|| format!("downloaded file missing: {}", tmp.display()))?
        .len();
    if size == 0 {
        bail!("empty download from {}", host_of(url));
    }
    if expected.is_some_and(|limit| size != limit) {
        bail!("unexpected recovery image size: {size} bytes");
    }
    Ok(size)
}

pub fn host_of(url: &str) -> &str {
    let after_scheme = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    after_scheme.split('/').next().unwrap_or(after_scheme)
}

/// File name from the last path segment of a URL, percent-decoded where
/// needed. Never returns a path with separators.
pub fn url_basename(url: &str) -> Option<String> {
    let no_frag = url.split('#').next().unwrap_or(url);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    let after = no_query
        .strip_prefix("http://")
        .or_else(|| no_query.strip_prefix("https://"))
        .unwrap_or(no_query);
    let path = after.find('/').map(|i| &after[i..]).unwrap_or("");
    let seg = path.trim_end_matches('/').rsplit('/').next()?;
    if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') {
        return None;
    }
    Some(seg.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_downloads_never_replace_previous_file() {
        use std::io::BufRead;
        let dir = std::env::temp_dir().join(format!("wsm-http-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let dest = dir.join("image");
        std::fs::write(&dest, b"original").unwrap();
        for (status, length, body, valid) in [
            (200, 0, "", false),
            (200, 8, "short", false),
            (206, 4, "part", false),
            (404, 4, "oops", false),
            (200, 4, "good", true),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/image", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                for line in std::io::BufReader::new(&stream).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").unwrap();
            });
            let result = CurlHttp.download(&url, &[], &dest);
            assert_eq!(result.is_ok(), valid, "{result:?}");
            server.join().unwrap();
            let expected: &[u8] = if valid { b"good" } else { b"original" };
            assert_eq!(std::fs::read(&dest).unwrap(), expected);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resumes_http_image_or_restarts_if_server_ignores_range() {
        use std::io::BufRead;
        for ranges in [true, false] {
            let partial = PendingFile::new(&std::env::temp_dir().join("test.dmg")).unwrap();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/image", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                for request in 0..3 {
                    let (mut stream, _) = listener.accept().unwrap();
                    let headers = std::io::BufReader::new(&stream)
                        .lines()
                        .map_while(Result::ok)
                        .take_while(|line| !line.is_empty())
                        .collect::<Vec<_>>();
                    assert_eq!(
                        headers
                            .iter()
                            .any(|line| line.eq_ignore_ascii_case("Range: bytes=4-")),
                        request == 1
                    );
                    let response = match request {
                        0 => "200 OK\r\nContent-Length: 8\r\n\r\ngood",
                        1 if ranges => "206 Partial Content\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\n\r\ndata",
                        _ => "200 OK\r\nContent-Length: 8\r\n\r\ngooddata",
                    };
                    write!(stream, "HTTP/1.1 {response}").unwrap();
                    if request == 1 && ranges {
                        break;
                    }
                }
            });
            assert!(CurlHttp.download_image(&url, &[], &partial.0, 8).is_err());
            assert_eq!(std::fs::read(&partial.0).unwrap(), b"good");
            assert_eq!(
                CurlHttp.download_image(&url, &[], &partial.0, 8).unwrap(),
                8
            );
            assert_eq!(std::fs::read(&partial.0).unwrap(), b"gooddata");
            server.join().unwrap();
        }
    }

    #[test]
    fn parses_simple_response() {
        let raw = b"HTTP/1.1 200 OK\r\nSet-Cookie: session=abc; path=/\r\nContent-Type: text/plain\r\n\r\nAP: x\nAU: y\n";
        let r = parse_http_response(raw).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.header("content-type"), Some("text/plain"));
        assert_eq!(parse_set_cookie_session(&r).as_deref(), Some("session=abc"));
        assert_eq!(r.body, b"AP: x\nAU: y\n");
    }

    #[test]
    fn skips_continue_block() {
        let raw = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nX-A: 1\r\n\r\nbody";
        let r = parse_http_response(raw).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.header("x-a"), Some("1"));
        assert_eq!(r.body, b"body");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_http_response(b"").is_err());
        assert!(parse_http_response(b"not http\r\n\r\n").is_err());
    }

    #[test]
    fn url_basename_strips_queries_and_dirs() {
        assert_eq!(
            url_basename("http://x/y/RecoveryImage.dmg?x=1").as_deref(),
            Some("RecoveryImage.dmg")
        );
        assert_eq!(url_basename("https://x/y/").as_deref(), Some("y"));
        assert_eq!(url_basename("http://x/"), None);
        assert_eq!(
            url_basename("http://x/a%20b.dmg").as_deref(),
            Some("a%20b.dmg")
        );
    }

    #[test]
    fn host_extraction() {
        assert_eq!(
            host_of("http://osrecovery.apple.com/InstallationPayload"),
            "osrecovery.apple.com"
        );
        assert_eq!(host_of("https://github.com/a/b"), "github.com");
    }
}
