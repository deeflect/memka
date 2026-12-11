use crate::mcp::{self, McpSession};
use memka::{Result, store::Store};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::Path,
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

const BODY_LIMIT: usize = 4 << 20;
const BAD: &str = "400 Bad Request";
const MISSING: &str = "404 Not Found";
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
    fn send(self, mut stream: TcpStream) -> io::Result<()> {
        let body = self.body.map(|v| v.to_string()).unwrap_or_default();
        let mut headers = format!("HTTP/1.1 {}\r\nConnection: close\r\n", self.status);
        if self.status != "204 No Content" {
            headers.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        if !body.is_empty() {
            headers.push_str("Content-Type: application/json\r\n");
        }
        if let Some(id) = self.session {
            headers.push_str(&format!("Mcp-Session-Id: {id}\r\n"));
        }
        if let Some(allow) = self.allow {
            headers.push_str(&format!("Allow: {allow}\r\n"));
        }
        headers.push_str("\r\n");
        stream.write_all(headers.as_bytes())?;
        stream.write_all(body.as_bytes())?;
        stream.shutdown(Shutdown::Write)
    }
}

type HttpResult<T> = std::result::Result<T, &'static str>;

fn local_origin(origin: &str) -> bool {
    let Some(host) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|s| {
        host == *s
            || host
                .strip_prefix(s)
                .and_then(|p| p.strip_prefix(':'))
                .is_some_and(|p| p.parse::<u16>().is_ok())
    })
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
                    .map_err(|_| INTERNAL)?;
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

fn request(stream: &TcpStream, state: &Mutex<State>) -> HttpResult<Reply> {
    let mut reader = BufReader::new(stream);
    // Limit the whole header block, including an unterminated request line.
    let mut headers = (&mut reader).take(16 * 1024);
    let mut line = String::new();
    headers.read_line(&mut line).map_err(|_| BAD)?;
    let mut parts = line.strip_suffix("\r\n").ok_or(BAD)?.split(' ');
    let method = parts.next().ok_or(BAD)?.to_owned();
    let path = parts.next().ok_or(BAD)?.to_owned();
    if parts.next() != Some("HTTP/1.1") || parts.next().is_some() {
        return Err(BAD);
    }

    let mut length = None;
    let mut session = None;
    let mut json_content = None;
    loop {
        line.clear();
        headers.read_line(&mut line).map_err(|_| BAD)?;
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
                if json_content.is_some() {
                    return Err(BAD);
                }
                let mime = value.split_once(';').map_or(value, |(mime, _)| mime).trim();
                json_content = Some(mime.eq_ignore_ascii_case("application/json"));
            }
            _ => {}
        }
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/healthz") => {
            let mut s = state.lock().map_err(|_| INTERNAL)?;
            s.store.refresh().map_err(|_| INTERNAL)?;
            Ok(Reply::new(
                "200 OK",
                Some(
                    json!({"status":"ok", "notes":s.store.index().catalog.notes.len(),"version":env!("CARGO_PKG_VERSION")}),
                ),
            ))
        }
        ("POST", "/mcp") => {
            if json_content != Some(true) {
                return Err("415 Unsupported Media Type");
            }
            let mut body = vec![0; length.ok_or(BAD)?];
            reader.read_exact(&mut body).map_err(|_| BAD)?;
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
        (_, "/healthz" | "/mcp") => {
            let mut reply = Reply::new("405 Method Not Allowed", None);
            reply.allow = Some(if path == "/mcp" {
                "POST, DELETE"
            } else {
                "GET"
            });
            Ok(reply)
        }
        _ => Err(MISSING),
    }
}

pub fn serve(root: &Path, bind: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    let store = Store::open_watched(root)?;
    #[cfg(not(target_os = "linux"))]
    let store = Store::open(root, false)?;
    let state = Mutex::new(State {
        store,
        sessions: HashMap::new(),
    });
    let listener = TcpListener::bind(bind)?;
    eprintln!("memka listening on {}", listener.local_addr()?);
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
                    let timeout = Some(Duration::from_secs(10));
                    if stream
                        .set_read_timeout(timeout)
                        .and_then(|()| stream.set_write_timeout(timeout))
                        .is_err()
                    {
                        continue;
                    }
                    let reply =
                        request(&stream, &state).unwrap_or_else(|status| Reply::new(status, None));
                    let _ = reply.send(stream);
                }
            });
        }
    });
    Ok(())
}
