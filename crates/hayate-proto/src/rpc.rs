//! Newline-delimited JSON-RPC used between `hayate`/`hayate-tui` and `hayated`.
//!
//! Request:  `{"id":1,"method":"start","params":{"name":"macos"}}`
//! Response: `{"id":1,"ok":true,"result":{...}}` or `{"id":1,"ok":false,"error":"..."}`

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }
    pub fn err(id: u64, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
    pub fn into_result(self) -> Result<Value, RpcError> {
        if self.ok {
            Ok(self.result.unwrap_or(Value::Null))
        } else {
            Err(RpcError::Server(
                self.error.unwrap_or_else(|| "unknown daemon error".into()),
            ))
        }
    }
}

#[derive(Debug)]
pub enum RpcError {
    /// Socket missing or connection refused: the daemon is not running.
    NotRunning,
    Io(std::io::Error),
    Protocol(String),
    Server(String),
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpcError::NotRunning => write!(f, "hayated is not running"),
            RpcError::Io(e) => write!(f, "daemon connection error: {e}"),
            RpcError::Protocol(e) => write!(f, "invalid daemon response: {e}"),
            RpcError::Server(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RpcError {}

pub fn call(socket: &Path, method: &str, params: Value) -> Result<Value, RpcError> {
    call_timeout(socket, method, params, Duration::from_secs(30))
}

pub fn call_timeout(
    socket: &Path,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, RpcError> {
    use std::os::unix::net::UnixStream;
    let mut stream = match UnixStream::connect(socket) {
        Ok(s) => s,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.kind() == std::io::ErrorKind::ConnectionRefused =>
        {
            return Err(RpcError::NotRunning)
        }
        Err(e) => return Err(RpcError::Io(e)),
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = Request {
        id: 1,
        method: method.to_string(),
        params,
    };
    let mut line = serde_json::to_string(&req).map_err(|e| RpcError::Protocol(e.to_string()))?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(RpcError::Io)?;
    stream.flush().map_err(RpcError::Io)?;
    let mut reader = BufReader::new(stream);
    let mut buf = String::new();
    reader.read_line(&mut buf).map_err(RpcError::Io)?;
    if buf.len() > MAX_LINE_BYTES {
        return Err(RpcError::Protocol("response too large".into()));
    }
    if buf.trim().is_empty() {
        return Err(RpcError::Protocol("empty response".into()));
    }
    let resp: Response = serde_json::from_str(buf.trim()).map_err(|e| {
        RpcError::Protocol(format!(
            "{e}: {}",
            buf.trim().chars().take(200).collect::<String>()
        ))
    })?;
    resp.into_result()
}

pub fn ping(socket: &Path) -> bool {
    call_timeout(socket, "ping", Value::Null, Duration::from_millis(700)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    #[test]
    fn call_roundtrip_and_server_error() {
        let dir = std::env::temp_dir().join(format!("hayate-rpc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("d.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let srv = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: Request = serde_json::from_str(line.trim()).unwrap();
                let resp = if req.method == "ping" {
                    Response::ok(req.id, serde_json::json!({"pong": true}))
                } else {
                    Response::err(req.id, "nope")
                };
                let mut out = serde_json::to_string(&resp).unwrap();
                out.push('\n');
                stream.write_all(out.as_bytes()).unwrap();
            }
        });
        let r = call(&sock, "ping", Value::Null).unwrap();
        assert_eq!(r["pong"], true);
        match call(&sock, "bad", Value::Null) {
            Err(RpcError::Server(m)) => assert_eq!(m, "nope"),
            other => panic!("unexpected: {other:?}"),
        }
        srv.join().unwrap();
        // After the listener is gone the socket file lingers but connect fails.
        match call_timeout(&sock, "ping", Value::Null, Duration::from_millis(200)) {
            Err(RpcError::NotRunning) => {}
            other => panic!("unexpected: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_socket_is_not_running() {
        let r = call(
            std::path::Path::new("/nonexistent/hayate.sock"),
            "ping",
            Value::Null,
        );
        assert!(matches!(r, Err(RpcError::NotRunning)));
    }
}
