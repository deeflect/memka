use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

struct Server {
    child: Child,
    addr: SocketAddr,
    root: tempfile::TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start() -> Self {
        Self::start_with_env(&[])
    }
    fn start_with_env(vars: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_memka"));
        cmd.args(["serve", "--bind", "127.0.0.1:0", "--root"])
            .arg(root.path())
            .env_remove("MEMKA_TOKEN")
            .env_remove("MEMKA_HTTP_TIMEOUT_MS")
            .env_remove("MEMKA_REFRESH_SECS")
            .stderr(Stdio::piped());
        for (k, v) in vars {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let addr = line
            .trim()
            .strip_prefix("memka listening on ")
            .unwrap()
            .parse()
            .unwrap();
        Self { child, addr, root }
    }
    fn raw(&self, request: &str) -> Response {
        let mut stream = TcpStream::connect(self.addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        let header = |name: &str| {
            headers
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim().to_owned())
        };
        let length = if status == 204 {
            assert!(header("content-length").is_none());
            0
        } else {
            header("content-length").unwrap().parse().unwrap()
        };
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let body = if body.is_empty() {
            Value::Null
        } else {
            assert_eq!(header("content-type").as_deref(), Some("application/json"));
            serde_json::from_slice(&body).unwrap()
        };
        Response {
            status,
            body,
            session: header("mcp-session-id"),
        }
    }
    fn request(&self, method: &str, path: &str, session: &str, body: &str) -> Response {
        let session = if session.is_empty() {
            String::new()
        } else {
            format!("mcp-session-id: {session}\r\nMCP-Protocol-Version: 2025-11-25\r\n")
        };
        self.raw(&format!("{method} {path} HTTP/1.1\r\nHost: {}\r\n{session}Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", self.addr, body.len()))
    }
    fn post(&self, session: &str, req: Value) -> Response {
        self.request("POST", "/mcp", session, &req.to_string())
    }
    fn initialize(&self) -> String {
        let reply = self.post("", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}));
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body["result"]["protocolVersion"], "2025-11-25");
        let session = reply.session.unwrap();
        assert!(!session.is_empty());
        let reply = self.post(
            &session,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        );
        assert_eq!(reply.status, 202);
        assert!(reply.body.is_null());
        assert_eq!(reply.session.as_ref(), Some(&session));
        session
    }
    fn tool(&self, session: &str, name: &str, args: Value) -> Value {
        let reply = self.post(session, json!({"jsonrpc":"2.0","id":"call","method":"tools/call","params":{"name":name,"arguments":args}}));
        assert_eq!(reply.status, 200);
        assert_eq!(reply.session.as_deref(), Some(session));
        assert_eq!(reply.body["id"], "call");
        let result = &reply.body["result"];
        assert_eq!(result["isError"], false, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}
struct Response {
    status: u16,
    body: Value,
    session: Option<String>,
}

#[test]
fn http_lifecycle_tools_and_external_refresh() {
    #[cfg(target_os = "linux")]
    let server = Server::start();
    #[cfg(not(target_os = "linux"))]
    let server = Server::start_with_env(&[("MEMKA_REFRESH_SECS", "0")]);
    let health = || server.request("GET", "/healthz", "", "");
    let h = health();
    assert_eq!(h.status, 200);
    assert_eq!(
        h.body,
        json!({"status":"ok","notes":0,"version":env!("CARGO_PKG_VERSION")})
    );
    let session = server.initialize();
    let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
    let reply = server.post(&session, list.clone());
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body["result"]["tools"].as_array().unwrap().len(), 5);
    let tool = |name, args| server.tool(&session, name, args);
    tool(
        "mem_write",
        json!({"path":"orbit.md","title":"Orbit","content":"Crimson orbit"}),
    );
    assert_eq!(
        tool("mem_search", json!({"query":"Crimson"}))[0]["id"],
        "orbit.md"
    );
    let read = || tool("mem_read", json!({"identifier":"orbit.md"}));
    let note = read();
    assert!(note["content"].as_str().unwrap().contains("Crimson orbit"));
    tool(
        "mem_edit",
        json!({"identifier":"orbit.md","command":"append","content":"Warm plasma","expected_checksum":note["checksum"]}),
    );
    assert!(read()["content"].as_str().unwrap().contains("Warm plasma"));
    assert_eq!(
        tool("mem_context", json!({"command":"recent"}))[0]["path"],
        "orbit.md"
    );

    let root = server.root.path();
    fs::write(root.join(".incoming"), "# Zephyr\n\nA violet turbine").unwrap();
    fs::rename(root.join(".incoming"), root.join("orbit.md")).unwrap();
    let start = Instant::now();
    let search = || tool("mem_search", json!({"query":"violet turbine"}));
    assert!(
        search()[0]["text"]
            .as_str()
            .unwrap()
            .contains("violet turbine")
    );
    let refresh = start.elapsed();
    let mut samples: Vec<_> = (0..101)
        .map(|_| {
            let start = Instant::now();
            search();
            start.elapsed()
        })
        .collect();
    samples.sort_unstable();
    eprintln!(
        "one-note loopback mem_search (101 fresh TCP connections) p50 {:?}, p95 {:?}; first search after rename {:?}",
        samples[50], samples[95], refresh
    );
    fs::remove_file(root.join("orbit.md")).unwrap();
    assert_eq!(health().body["notes"], 0);
    assert_eq!(server.request("DELETE", "/mcp", &session, "").status, 204);
    assert_eq!(server.post(&session, list).status, 404);
}

#[test]
fn moved_subtree_is_watched_for_later_edits() {
    #[cfg(target_os = "linux")]
    let server = Server::start();
    #[cfg(not(target_os = "linux"))]
    let server = Server::start_with_env(&[("MEMKA_REFRESH_SECS", "0")]);
    let session = server.initialize();
    let root = server.root.path();
    let synced = root.join("incoming/nested");
    fs::create_dir_all(root.join(".staging/nested")).unwrap();
    fs::write(root.join(".staging/nested/one.md"), "# Violet turbine").unwrap();
    fs::rename(root.join(".staging"), root.join("incoming")).unwrap();
    let search = |query| server.tool(&session, "mem_search", json!({"query":query}));
    assert!(
        search("violet")[0]["text"]
            .as_str()
            .unwrap()
            .contains("Violet turbine")
    );
    fs::write(synced.join("one.md"), "# Amber signal").unwrap();
    assert!(
        search("amber")[0]["text"]
            .as_str()
            .unwrap()
            .contains("Amber signal")
    );
    fs::rename(root.join("incoming"), root.join(".archived")).unwrap();
    assert_eq!(search("amber"), json!([]));
}

#[test]
fn concurrent_sessions_serialize_edits() {
    let server = Server::start();
    let ids: Vec<_> = (0..8).map(|_| server.initialize()).collect();
    assert_ne!(ids[0], ids[1]);
    server.tool(
        &ids[0],
        "mem_write",
        json!({"path":"shared.md","content":"Shared"}),
    );
    let barrier = Barrier::new(ids.len());
    thread::scope(|scope| {
        for (i, id) in ids.iter().enumerate() {
            let (barrier, server) = (&barrier, &server);
            scope.spawn(move || {
                barrier.wait();
                server.tool(id,"mem_edit",json!({"identifier":"shared.md","command":"append","content":format!("writer-{i}")}));
            });
        }
    });
    let note = server.tool(&ids[0], "mem_read", json!({"identifier":"shared.md"}));
    for i in 0..ids.len() {
        assert_eq!(
            note["content"]
                .as_str()
                .unwrap()
                .matches(&format!("writer-{i}"))
                .count(),
            1
        )
    }
}

#[test]
fn bad_requests_are_bounded_and_leave_the_server_available() {
    let server = Server::start();
    for (headers, status) in [
        ("Content-Length: 4194305", 413),
        ("Content-Length: 0\r\nContent-Length: 1", 400),
        ("Transfer-Encoding: chunked", 400),
        ("Origin: https://untrusted.example", 403),
        ("MCP-Protocol-Version: wrong", 400),
        ("Content-Length: invalid", 400),
        ("Content-Type: text/plain", 415),
    ] {
        assert_eq!(
            server
                .raw(&format!(
                    "POST /mcp HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n\r\n"
                ))
                .status,
            status
        );
    }
    assert_eq!(
        server
            .raw(&format!(
                "GET /healthz HTTP/1.1\r\nX: {}",
                "x".repeat(16 * 1024)
            ))
            .status,
        400
    );
    assert_eq!(
        server.request("POST", "/mcp", "", "{").body["error"]["code"],
        -32700
    );
    assert_eq!(
        server
            .post("", json!({"jsonrpc":"2.0","method":"tools/list","id":1}))
            .status,
        400
    );
    assert_eq!(server.request("GET", "/mcp", "", "").status, 405);
    assert_eq!(server.request("GET", "/missing", "", "").status, 404);
    assert_eq!(
        server
            .raw("GET /healthz HTTP/1.1\r\nHost: untrusted.example\r\n\r\n")
            .status,
        403
    );
    assert_eq!(
        server
            .raw("GET /healthz HTTP/1.1\r\nHost: localhost:+80\r\n\r\n")
            .status,
        403
    );
    assert_eq!(
        server
            .raw("POST /mcp HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost.evil.com\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}")
            .status,
        403
    );
    assert_eq!(
        server
            .raw("POST /mcp HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:3000\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: 2\r\n\r\n{}")
            .status,
        400
    );
    assert_eq!(server.request("DELETE", "/mcp", "", "").status, 400);
    assert_eq!(server.request("DELETE", "/mcp", "nonexistent", "").status, 404);
    let session = server.initialize();
    assert_eq!(
        server
            .post(
                &session,
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}})
            )
            .status,
        400
    );
    assert_eq!(server.request("GET", "/healthz", "", "").status, 200);
}

#[test]
fn slow_drip_clients_hit_wall_clock_deadline() {
    let server = Server::start_with_env(&[("MEMKA_HTTP_TIMEOUT_MS", "300")]);
    let mut streams: Vec<_> = (0..8)
        .map(|_| {
            let mut s = TcpStream::connect(server.addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            s.write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\n")
                .unwrap();
            s
        })
        .collect();
    for _ in 0..5 {
        thread::sleep(Duration::from_millis(90));
        for s in &mut streams {
            let _ = s.write_all(b"X");
        }
    }
    let mut got_408 = 0;
    for s in streams {
        let mut resp = String::new();
        let _ = BufReader::new(s).read_line(&mut resp);
        if resp.contains("408") {
            got_408 += 1;
        }
    }
    assert!(got_408 >= 1, "expected slow clients to receive 408");
    assert_eq!(server.request("GET", "/healthz", "", "").status, 200);
}

#[test]
fn bearer_token_guards_mcp_when_configured() {
    let server = Server::start_with_env(&[("MEMKA_TOKEN", "top-secret-token-123")]);
    assert_eq!(server.request("GET", "/healthz", "", "").status, 200);
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
    // Missing token -> 401
    assert_eq!(server.request("POST", "/mcp", "", &init).status, 401);
    // Wrong token -> 401
    assert_eq!(
        server
            .raw(&format!(
                "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer wrong\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init}",
                server.addr,
                init.len()
            ))
            .status,
        401
    );
    // Valid token -> 200
    let ok = server.raw(&format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer top-secret-token-123\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init}",
        server.addr,
        init.len()
    ));
    assert_eq!(ok.status, 200);
    let sid = ok.session.unwrap();
    // DELETE without token -> 401; with token -> 204
    assert_eq!(server.request("DELETE", "/mcp", &sid, "").status, 401);
    // 401 response includes WWW-Authenticate: Bearer
    {
        let mut s = TcpStream::connect(server.addr).unwrap();
        s.write_all(
            format!(
                "POST /mcp HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}",
                server.addr
            )
            .as_bytes(),
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.contains("401 Unauthorized"));
        assert!(resp.contains("WWW-Authenticate: Bearer"));
    }
    assert_eq!(
        server
            .raw(&format!(
                "DELETE /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer top-secret-token-123\r\nMcp-Session-Id: {sid}\r\n\r\n",
                server.addr
            ))
            .status,
        204
    );

    // Invalid MEMKA_TOKEN or MEMKA_HTTP_TIMEOUT_MS fails fast at startup
    let dir = tempfile::tempdir().unwrap();
    for (k, v) in [
        ("MEMKA_TOKEN", " trailing "),
        ("MEMKA_HTTP_TIMEOUT_MS", "0"),
        ("MEMKA_HTTP_TIMEOUT_MS", "abc"),
        ("MEMKA_HTTP_TIMEOUT_MS", "18446744073709551615"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_memka"))
            .args(["serve", "--bind", "127.0.0.1:0", "--root"])
            .arg(dir.path())
            .env(k, v)
            .output()
            .unwrap();
        assert!(!out.status.success(), "expected startup failure for {k}={v}");
    }
}

#[test]
fn hint_endpoint_matches_budget_cwd_fallback_and_guards() {
    let server = Server::start();
    let session = server.initialize();

    // Empty vault -> empty hints string
    let empty = server.request("POST", "/hint", "", &json!({"prompt":"rivets"}).to_string());
    assert_eq!(empty.status, 200);
    assert_eq!(empty.body, json!({"hints": ""}));

    server.tool(
        &session,
        "mem_write",
        json!({"path":"red/a.md","title":"Red","project":"red","content":"- [decision] Choose red rivets for hulls."}),
    );
    server.tool(
        &session,
        "mem_write",
        json!({"path":"blue/b.md","title":"Blue","project":"blue","content":"- [gotcha] Choose blue rivets for wings."}),
    );

    // Match with project boost via cwd
    let hit = server.request(
        "POST",
        "/hint",
        "",
        &json!({"prompt":"rivets","cwd":"/work/blue"}).to_string(),
    );
    assert_eq!(hit.status, 200);
    let text = hit.body["hints"].as_str().unwrap();
    assert!(text.starts_with("<memory-hints>\n[gotcha] Choose blue rivets for wings.\n"));
    assert!(text.ends_with("\n</memory-hints>"));

    // Plain-text fallback body (Content-Type: text/plain and omitted Content-Type)
    let plain = server.raw(&format!(
        "POST /hint HTTP/1.1\r\nHost: {}\r\nContent-Type: text/plain\r\nContent-Length: 6\r\n\r\nrivets",
        server.addr
    ));
    assert_eq!(plain.status, 200);
    assert!(
        plain.body["hints"]
            .as_str()
            .unwrap()
            .contains("<memory-hints>\n")
    );
    let bare = server.raw(&format!(
        "POST /hint HTTP/1.1\r\nHost: {}\r\nContent-Length: 6\r\n\r\nrivets",
        server.addr
    ));
    assert_eq!(bare.status, 200);
    assert!(
        bare.body["hints"]
            .as_str()
            .unwrap()
            .contains("rivets")
    );

    // Empty/unmatched queries and tight budget_bytes limit
    for unmatched in ["   ", "99999"] {
        let miss = server.request(
            "POST",
            "/hint",
            "",
            &json!({"prompt": unmatched}).to_string(),
        );
        assert_eq!(miss.status, 200);
        assert_eq!(miss.body, json!({"hints": ""}));
    }

    let tight = server.request(
        "POST",
        "/hint",
        "",
        &json!({"prompt":"rivets","budget_bytes":10}).to_string(),
    );
    assert_eq!(tight.status, 200);
    assert_eq!(tight.body, json!({"hints": ""}));

    let single = server.request(
        "POST",
        "/hint",
        "",
        &json!({"prompt":"rivets","cwd":"/work/blue","budget_bytes":45}).to_string(),
    );
    assert_eq!(single.status, 200);
    assert_eq!(
        single.body,
        json!({"hints": "<memory-hints>\n[gotcha] Choose blue rivets for wings.\n</memory-hints>"})
    );

    // Method, Host, Origin, and malformed JSON guards
    assert_eq!(server.request("GET", "/hint", "", "").status, 405);
    assert_eq!(server.request("POST", "/hint", "", "{bad").status, 400);
    assert_eq!(
        server
            .raw("POST /hint HTTP/1.1\r\nHost: evil.example\r\nContent-Length: 6\r\n\r\nrivets")
            .status,
        403
    );
    assert_eq!(
        server
            .raw(&format!(
                "POST /hint HTTP/1.1\r\nHost: {}\r\nOrigin: https://evil.example\r\nContent-Length: 6\r\n\r\nrivets",
                server.addr
            ))
            .status,
        403
    );

    // Bearer MEMKA_TOKEN auth guard on /hint
    let authed = Server::start_with_env(&[("MEMKA_TOKEN", "hint-secret-token")]);
    assert_eq!(
        authed
            .request("POST", "/hint", "", &json!({"prompt":"rivets"}).to_string())
            .status,
        401
    );
    let body = json!({"prompt":"rivets"}).to_string();
    let ok = authed.raw(&format!(
        "POST /hint HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer hint-secret-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        authed.addr,
        body.len()
    ));
    assert_eq!(ok.status, 200);
    assert_eq!(ok.body, json!({"hints": ""}));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn refresh_ttl_caches_external_writes_and_invalidates_on_mutations() {
    let server = Server::start();
    let session = server.initialize();
    let root = server.root.path();

    // External write stays cached during the default 5s TTL window.
    fs::write(
        root.join("ext.md"),
        "---\ntitle: Ext\n---\n- [decision] Keep tungsten.",
    )
    .unwrap();
    assert_eq!(server.request("GET", "/healthz", "", "").body["notes"], 0);

    // Local mem_write immediately invalidates and picks up both notes.
    server.tool(
        &session,
        "mem_write",
        json!({"path":"local.md","title":"Local","content":"- [decision] Keep vanadium."}),
    );
    assert_eq!(server.request("GET", "/healthz", "", "").body["notes"], 2);
    let hint = server.request(
        "POST",
        "/hint",
        "",
        &json!({"prompt":"vanadium"}).to_string(),
    );
    assert!(hint.body["hints"].as_str().unwrap().contains("Keep vanadium."));

    // Invalid MEMKA_REFRESH_SECS fails fast at startup.
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_memka"))
        .args(["serve", "--bind", "127.0.0.1:0", "--root"])
        .arg(dir.path())
        .env("MEMKA_REFRESH_SECS", "not-an-int")
        .output()
        .unwrap();
    assert!(!out.status.success());
}
