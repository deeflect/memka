use crate::mcp::{self, McpSession};
use memka::{Result, store::Store};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

const BODY_LIMIT: usize = 4 << 20;
const DEFAULT_HINT_BUDGET: usize = 188;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TIMEOUT_MS: u64 = 300_000;
const BAD: &str = "400 Bad Request";
const UNAUTHORIZED: &str = "401 Unauthorized";
const MISSING: &str = "404 Not Found";
const TIMEOUT: &str = "408 Request Timeout";
const INTERNAL: &str = "500 Internal Server Error";

struct Reply {
    status: &'static str,
    body: Option<Value>,
    session: Option<String>,
    allow: Option<&'static str>,
}
impl Reply {
    fn new(status: &'static str, body: Option<Value>) -> Self {
        Self {
            status,
            body,
            session: None,
            allow: None,
        }
    }
    fn send(self, mut stream: TcpStream, deadline: Instant) -> io::Result<()> {
        let body = self.body.map(|v| v.to_string()).unwrap_or_default();
        let mut headers = format!("HTTP/1.1 {}\r\nConnection: close\r\n", self.status);
        if self.status != "204 No Content" {
            headers.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        if !body.is_empty() {
            headers.push_str("Content-Type: application/json\r\n");
        }
        if self.status == UNAUTHORIZED {
            headers.push_str("WWW-Authenticate: Bearer\r\n");
        }
        if let Some(id) = self.session {
            headers.push_str(&format!("Mcp-Session-Id: {id}\r\n"));
        }
        if let Some(allow) = self.allow {
            headers.push_str(&format!("Allow: {allow}\r\n"));
        }
        headers.push_str("\r\n");
        write_all_deadline(&mut stream, headers.as_bytes(), deadline)?;
        write_all_deadline(&mut stream, body.as_bytes(), deadline)?;
        stream.shutdown(Shutdown::Write)
    }
}

fn write_all_deadline(stream: &mut TcpStream, mut buf: &[u8], deadline: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        let rem = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "write deadline exceeded"))?;
        stream.set_write_timeout(Some(rem))?;
        match stream.write(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write response",
                ));
            }
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

type HttpResult<T> = std::result::Result<T, &'static str>;

fn local_host(host: &str) -> bool {
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|s| {
        host.eq_ignore_ascii_case(s)
            || host
                .get(..s.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(s))
                && host[s.len()..]
                    .strip_prefix(':')
                    .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok())
    })
}

fn local_origin(origin: &str) -> bool {
    let Some(host) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    local_host(host)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let da = Sha256::digest(a);
    let db = Sha256::digest(b);
    let mut diff = 0u8;
    for (&x, &y) in da.iter().zip(db.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn check_deadline(stream: &TcpStream, deadline: Instant) -> HttpResult<()> {
    let rem = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(TIMEOUT)?;
    stream.set_read_timeout(Some(rem)).map_err(|_| INTERNAL)
}

fn map_read_err(e: io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => TIMEOUT,
        _ => BAD,
    }
}

fn read_body(
    stream: &TcpStream,
    reader: &mut impl Read,
    total: usize,
    deadline: Instant,
) -> HttpResult<Vec<u8>> {
    let mut body = vec![0; total];
    let mut read = 0;
    while read < total {
        check_deadline(stream, deadline)?;
        match reader.read(&mut body[read..]) {
            Ok(0) => return Err(BAD),
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_read_err(e)),
        }
    }
    Ok(body)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HintRequest {
    prompt: String,
    cwd: Option<PathBuf>,
    budget_bytes: Option<usize>,
}

fn parse_hint_body(content_type: Option<&str>, body: &[u8]) -> HttpResult<HintRequest> {
    let raw = std::str::from_utf8(body).map_err(|_| BAD)?;
    match content_type {
        Some("application/json") => serde_json::from_str(raw).map_err(|_| BAD),
        Some("text/plain") => Ok(HintRequest {
            prompt: raw.to_owned(),
            cwd: None,
            budget_bytes: None,
        }),
        None | Some("application/x-www-form-urlencoded") => {
            if raw.trim_start().starts_with('{')
                && let Ok(parsed) = serde_json::from_str(raw)
            {
                return Ok(parsed);
            }
            Ok(HintRequest {
                prompt: raw.to_owned(),
                cwd: None,
                budget_bytes: None,
            })
        }
        Some(_) => Err("415 Unsupported Media Type"),
    }
}

struct ServerConfig {
    loopback: bool,
    token: Option<String>,
}

struct State {
    store: Store,
    sessions: HashMap<String, (McpSession, Instant)>,
}
impl State {
    fn rpc(&mut self, req: Value, session: Option<String>) -> HttpResult<Reply> {
        let init = req["method"] == "initialize";
        if init && session.is_none() {
            let mut client = McpSession::default();
            let response = client.dispatch(&req, &mut self.store);
            let mut reply = Reply::new(BAD, response);
            if client.version.is_some() {
                let mut bytes = [0u8; 16];
                File::open("/dev/urandom")
                    .and_then(|mut f| f.read_exact(&mut bytes))
                    .map_err(|e| {
                        eprintln!("memka: session id entropy failed: {e}");
                        INTERNAL
                    })?;
                let id = format!("{:032x}", u128::from_be_bytes(bytes));
                // Abandoned clients should neither grow memory forever nor block new clients.
                if self.sessions.len() >= 1024
                    && let Some(oldest) = self
                        .sessions
                        .iter()
                        .min_by_key(|(_, (_, time))| *time)
                        .map(|(id, _)| id.clone())
                {
                    self.sessions.remove(&oldest);
                }
                self.sessions.insert(id.clone(), (client, Instant::now()));
                reply.session = Some(id);
                reply.status = "200 OK";
            }
            return Ok(reply);
        }
        let id = session.ok_or(BAD)?;
        let (client, touched) = self.sessions.get_mut(&id).ok_or(MISSING)?;
        if init {
            return Err(BAD);
        }
        *touched = Instant::now();
        let body = client.dispatch(&req, &mut self.store);
        let status = match &body {
            None => "202 Accepted",
            Some(v) if v["error"]["code"] == -32600 => BAD,
            Some(_) => "200 OK",
        };
        let mut reply = Reply::new(status, body);
        reply.session = Some(id);
        Ok(reply)
    }
}

fn request(
    stream: &TcpStream,
    state: &Mutex<State>,
    config: &ServerConfig,
    deadline: Instant,
) -> HttpResult<Reply> {
    let mut reader = BufReader::new(stream);
    // Limit the whole header block, including an unterminated request line.
    let mut headers = (&mut reader).take(16 * 1024);
    let mut line = String::new();
    check_deadline(stream, deadline)?;
    headers.read_line(&mut line).map_err(map_read_err)?;
    let mut parts = line.strip_suffix("\r\n").ok_or(BAD)?.split(' ');
    let method = parts.next().ok_or(BAD)?.to_owned();
    let path = parts.next().ok_or(BAD)?.to_owned();
    if parts.next() != Some("HTTP/1.1") || parts.next().is_some() {
        return Err(BAD);
    }

    let mut length = None;
    let mut session = None;
    let mut content_type = None;
    let mut authorization = None;
    loop {
        line.clear();
        check_deadline(stream, deadline)?;
        headers.read_line(&mut line).map_err(map_read_err)?;
        let line = line.strip_suffix("\r\n").ok_or(BAD)?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').ok_or(BAD)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        {
            return Err(BAD);
        }
        let value = value.trim_matches([' ', '\t']);
        match name.to_ascii_lowercase().as_str() {
            "transfer-encoding" => return Err(BAD),
            "host" if config.loopback && !local_host(value) => return Err("403 Forbidden"),
            "authorization" => {
                if authorization.is_some() {
                    return Err(BAD);
                }
                authorization = Some(value.to_owned());
            }
            "content-length" => {
                if length.is_some()
                    || value.is_empty()
                    || !value.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(BAD);
                }
                let n = value.parse().unwrap_or(usize::MAX);
                if n > BODY_LIMIT {
                    return Err("413 Payload Too Large");
                }
                length = Some(n);
            }
            "origin" if !local_origin(value) => return Err("403 Forbidden"),
            "mcp-protocol-version" if mcp::protocol_version(value).is_none() => return Err(BAD),
            "mcp-session-id" => {
                if session.is_some() {
                    return Err(BAD);
                }
                session = Some(value.to_owned());
            }
            "content-type" => {
                if content_type.is_some() {
                    return Err(BAD);
                }
                let mime = value.split_once(';').map_or(value, |(mime, _)| mime).trim();
                content_type = Some(mime.to_ascii_lowercase());
            }
            _ => {}
        }
    }
    if matches!(path.as_str(), "/mcp" | "/hint")
        && let Some(expected) = &config.token
    {
        let provided = authorization
            .as_deref()
            .and_then(|v| {
                let (scheme, rest) = v.split_once([' ', '\t'])?;
                scheme
                    .eq_ignore_ascii_case("bearer")
                    .then(|| rest.trim_matches([' ', '\t']))
            })
            .unwrap_or("");
        if !ct_eq(provided.as_bytes(), expected.as_bytes()) {
            return Err(UNAUTHORIZED);
        }
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/healthz") => {
            let mut s = state.lock().map_err(|_| INTERNAL)?;
            s.store.refresh().map_err(|e| {
                eprintln!("memka: healthz refresh failed: {e}");
                INTERNAL
            })?;
            Ok(Reply::new(
                "200 OK",
                Some(
                    json!({"status":"ok", "notes":s.store.index().catalog.notes.len(),"version":env!("CARGO_PKG_VERSION")}),
                ),
            ))
        }
        ("POST", "/hint") => {
            let body = read_body(stream, &mut reader, length.unwrap_or(0), deadline)?;
            let req = parse_hint_body(content_type.as_deref(), &body)?;
            let mut s = state.lock().map_err(|_| INTERNAL)?;
            s.store.refresh().map_err(|e| {
                eprintln!("memka: hint refresh failed: {e}");
                INTERNAL
            })?;
            let raw = s.store.index().hint(
                &req.prompt,
                req.cwd.as_deref(),
                req.budget_bytes.unwrap_or(DEFAULT_HINT_BUDGET),
            );
            let hints = if raw.is_empty() {
                String::new()
            } else {
                format!("<memory-hints>\n{raw}</memory-hints>")
            };
            Ok(Reply::new("200 OK", Some(json!({"hints": hints}))))
        }
        ("POST", "/mcp") => {
            if content_type.as_deref() != Some("application/json") {
                return Err("415 Unsupported Media Type");
            }
            let total = length.ok_or(BAD)?;
            let body = read_body(stream, &mut reader, total, deadline)?;
            let Ok(req) = serde_json::from_slice(&body) else {
                return Ok(Reply::new(BAD, Some(mcp::parse_error())));
            };
            state.lock().map_err(|_| INTERNAL)?.rpc(req, session)
        }
        ("DELETE", "/mcp") => {
            let id = session.ok_or(BAD)?;
            state
                .lock()
                .map_err(|_| INTERNAL)?
                .sessions
                .remove(&id)
                .ok_or(MISSING)?;
            Ok(Reply::new("204 No Content", None))
        }
        (_, "/healthz" | "/mcp" | "/hint") => {
            let mut reply = Reply::new("405 Method Not Allowed", None);
            reply.allow = Some(match path.as_str() {
                "/mcp" => "POST, DELETE",
                "/hint" => "POST",
                _ => "GET",
            });
            Ok(reply)
        }
        _ => Err(MISSING),
    }
}

fn parse_timeout_env() -> Result<Duration> {
    match std::env::var("MEMKA_HTTP_TIMEOUT_MS") {
        Err(std::env::VarError::NotPresent) => Ok(REQUEST_TIMEOUT),
        Err(e) => Err(format!("invalid MEMKA_HTTP_TIMEOUT_MS: {e}").into()),
        Ok(raw) => {
            let ms: u64 = raw
                .parse()
                .map_err(|_| format!("MEMKA_HTTP_TIMEOUT_MS must be an integer 1..={MAX_TIMEOUT_MS}"))?;
            if !(1..=MAX_TIMEOUT_MS).contains(&ms) {
                return Err(format!(
                    "MEMKA_HTTP_TIMEOUT_MS must be in 1..={MAX_TIMEOUT_MS}, got {ms}"
                )
                .into());
            }
            Ok(Duration::from_millis(ms))
        }
    }
}

fn parse_token_env() -> Result<Option<String>> {
    match std::env::var("MEMKA_TOKEN") {
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(format!("invalid MEMKA_TOKEN: {e}").into()),
        Ok(raw) if raw.is_empty() => Ok(None),
        Ok(raw) => {
            if raw != raw.trim() || raw.bytes().any(|b| b < 0x21 || b == 0x7f) {
                return Err(
                    "MEMKA_TOKEN must not contain whitespace or control characters".into(),
                );
            }
            Ok(Some(raw))
        }
    }
}

fn recover_poisoned(state: &Mutex<State>, reopen: impl FnOnce() -> Result<Store>) {
    if let Err(poisoned) = state.lock() {
        let mut guard = poisoned.into_inner();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(reopen)) {
            Ok(Ok(fresh)) => {
                guard.store = fresh;
                state.clear_poison();
            }
            Ok(Err(e)) => {
                eprintln!("memka: store reopen failed after panic (staying poisoned): {e}");
            }
            Err(_) => {
                eprintln!("memka: store reopen panicked during recovery (staying poisoned)");
            }
        }
    }
}

pub fn serve(root: &Path, bind: &str) -> Result<()> {
    let timeout = parse_timeout_env()?;
    let token = parse_token_env()?;
    let store = Store::open_watched(root)?;
    let state = Mutex::new(State {
        store,
        sessions: HashMap::new(),
    });
    let listener = TcpListener::bind(bind)?;
    let addr = listener.local_addr()?;
    let config = ServerConfig {
        loopback: addr.ip().is_loopback(),
        token,
    };
    if !config.loopback && config.token.is_none() {
        eprintln!("memka: warning: listening on non-loopback {addr} without MEMKA_TOKEN");
    }
    eprintln!("memka listening on {addr}");
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for stream in listener.incoming() {
                    let stream = match stream {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln!("memka: accept: {e}");
                            thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    };
                    let deadline = Instant::now() + timeout;
                    if let Err(e) = stream
                        .set_read_timeout(Some(timeout))
                        .and_then(|()| stream.set_write_timeout(Some(timeout)))
                    {
                        eprintln!("memka: set_timeout: {e}");
                        continue;
                    }
                    let reply = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        request(&stream, &state, &config, deadline)
                    })) {
                        Ok(Ok(reply)) => reply,
                        Ok(Err(status)) => Reply::new(status, None),
                        Err(_) => {
                            eprintln!("memka: recovered from worker panic");
                            recover_poisoned(&state, || Store::open_watched(root));
                            Reply::new(INTERNAL, None)
                        }
                    };
                    // Ensure error replies (including 408) get a short bounded write window while
                    // still enforcing a strict wall-clock deadline against slow readers.
                    let write_deadline = deadline.max(Instant::now() + timeout.min(Duration::from_secs(2)));
                    let _ = reply.send(stream, write_deadline);
                }
            });
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ct_eq_and_local_host_edge_cases() {
        assert!(ct_eq(b"secret", b"secret"));
        assert!(!ct_eq(b"secret", b"secre"));
        assert!(!ct_eq(b"secret", b"secret1"));
        assert!(!ct_eq(b"secret", b"secreu"));
        assert!(local_host("localhost:8001"));
        assert!(!local_host("localhost:+80"));
        assert!(!local_host("127.0.0.1:+8000"));
    }

    #[test]
    fn recover_poisoned_keeps_poison_when_reopen_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), false).unwrap();
        let state = Mutex::new(State {
            store,
            sessions: HashMap::new(),
        });
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = state.lock().unwrap();
            panic!("simulated worker panic");
        }));
        assert!(state.is_poisoned());
        recover_poisoned(&state, || Err("reopen failed".into()));
        assert!(state.is_poisoned());
        recover_poisoned(&state, || Store::open(dir.path(), false));
        assert!(!state.is_poisoned());
    }

    #[test]
    fn parse_hint_body_accepts_json_and_plaintext_fallback() {
        let j = parse_hint_body(
            Some("application/json"),
            br#"{"prompt":"deploy","cwd":"/work/ops","budget_bytes":120}"#,
        )
        .unwrap();
        assert_eq!(j.prompt, "deploy");
        assert_eq!(j.cwd.as_deref(), Some(Path::new("/work/ops")));
        assert_eq!(j.budget_bytes, Some(120));

        assert_eq!(parse_hint_body(Some("application/json"), b"{bad").err(), Some(BAD));
        assert_eq!(
            parse_hint_body(Some("application/json"), br#"{"prompt":"x","extra":1}"#).err(),
            Some(BAD)
        );
        assert_eq!(
            parse_hint_body(Some("image/png"), b"prompt").err(),
            Some("415 Unsupported Media Type")
        );

        let plain = parse_hint_body(Some("text/plain"), b"check rivets").unwrap();
        assert_eq!(plain.prompt, "check rivets");
        assert!(plain.cwd.is_none() && plain.budget_bytes.is_none());

        let fallback = parse_hint_body(None, b"bare prompt").unwrap();
        assert_eq!(fallback.prompt, "bare prompt");
    }
}
