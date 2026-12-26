use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
};

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn mcp_wire_and_external_cli_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bin = env!("CARGO_BIN_EXE_memka");
    let mut guard = ChildGuard(
        Command::new(bin)
            .args(["mcp", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut input = guard.0.stdin.take().unwrap();
    let mut output = BufReader::new(guard.0.stdout.take().unwrap());
    macro_rules! send {
        ($s:expr) => {{
            writeln!(input, "{}", $s).unwrap();
            input.flush().unwrap();
        }};
    }
    let mut read = || {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };
    // Invalid JSON, invalid UTF-8, and >4 MiB line all return -32700 without crashing the server
    send!("{bad");
    assert_eq!(read()["error"]["code"], -32700);
    input.write_all(b"\xff\xfe\n").unwrap();
    input.flush().unwrap();
    assert_eq!(read()["error"]["code"], -32700);
    let huge = vec![b'a'; (4 << 20) + 128];
    input.write_all(&huge).unwrap();
    input.write_all(b"\n").unwrap();
    input.flush().unwrap();
    assert_eq!(read()["error"]["code"], -32700);

    send!(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})
    );
    assert_eq!(read()["result"]["serverInfo"]["name"], "memka");
    send!(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    send!(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let list = read();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 5);
    assert!(list.to_string().len() <= 6144);
    let mem_read = tools.iter().find(|t| t["name"] == "mem_read").unwrap();
    assert_eq!(
        mem_read["inputSchema"]["properties"]["start_line"]["minimum"],
        1
    );
    assert_eq!(
        mem_read["inputSchema"]["properties"]["end_line"]["minimum"],
        1
    );

    // Explicit "arguments": null must normalize to {} (not fail serde null-type error)
    send!(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mem_context","arguments":null}})
    );
    let null_args = read();
    assert_eq!(null_args["result"]["isError"], true);
    assert!(
        null_args["result"]["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("identifier required")
    );

    macro_rules! tool{($name:expr,$args:expr)=>{{send!(json!({"jsonrpc":"2.0","id":"test","method":"tools/call","params":{"name":$name,"arguments":$args}}));let reply=read();assert_eq!(reply["id"],"test");let r=&reply["result"];assert_eq!(r["isError"],false,"{reply}");serde_json::from_str::<Value>(r["content"][0]["text"].as_str().unwrap()).unwrap()}}}
    let added = tool!(
        "mem_write",
        json!({"title":"Kestrel","content":"Kestrel uses sharded queues","tags":["ops"]})
    );
    let hits = tool!("mem_search", json!({"query":"Kestrel"}));
    assert_eq!(hits[0]["id"], added["path"]);
    let ok = Command::new(bin)
        .args(["add", "--root"])
        .arg(root)
        .args([
            "--text",
            "Solstice scheduling",
            "--tag",
            "team",
            "--source",
            "log",
        ])
        .output()
        .unwrap();
    assert!(ok.status.success());

    let hits = tool!(
        "mem_search",
        json!({"query":"Solstice","budget_tokens":2,"top_k":1})
    );
    assert_eq!(hits[0]["text"], "Solstice");
    fs::write(root.join("new.md"), "# Bramble demand").unwrap();
    assert_eq!(
        tool!("mem_context", json!({"command":"recent"}))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fs::remove_file(root.join("new.md")).unwrap();

    assert_eq!(
        tool!("mem_context", json!({"command":"recent"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let note = tool!(
        "mem_read",
        json!({"identifier":"Kestrel","include_content":false})
    );
    tool!(
        "mem_edit",
        json!({"identifier":"Kestrel","command":"set_metadata","metadata":{"locked":true},"expected_checksum":note["checksum"]})
    );
    send!(
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mem_edit","arguments":{"identifier":"Kestrel","command":"delete"}}})
    );
    let error = read();
    assert_eq!(error["result"]["isError"], true);
    assert_eq!(error["result"]["structuredContent"]["code"], "locked");
    drop(input);
    assert!(guard.0.wait().unwrap().success());
}

#[test]
fn cli_subcommands_help_and_hint_stdin_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bin = env!("CARGO_BIN_EXE_memka");

    let help = Command::new(bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8(help.stdout).unwrap();
    for needle in ["--version", "--notice", "--stdin", "install", "uninstall"] {
        assert!(help_text.contains(needle), "missing {needle} in --help");
    }

    let ver = Command::new(bin).arg("--version").output().unwrap();
    assert!(ver.status.success());
    assert!(String::from_utf8(ver.stdout).unwrap().contains("memka "));

    let notice = Command::new(bin).arg("--notice").output().unwrap();
    assert!(notice.status.success());
    assert!(!notice.stdout.is_empty());

    fs::write(
        root.join("ops.md"),
        "---\ntitle: Ops\n---\n- [decision] Use bronze gears for turbines.\n",
    )
    .unwrap();

    let idx = Command::new(bin).arg("index").arg(root).output().unwrap();
    assert!(idx.status.success());

    let search = Command::new(bin)
        .args(["search", "bronze gears", "--json", "--root"])
        .arg(root)
        .output()
        .unwrap();
    assert!(search.status.success());
    let hits: Value = serde_json::from_slice(&search.stdout).unwrap();
    assert_eq!(hits[0]["id"], "ops.md");

    // Invalid flags fail cleanly
    for bad in [
        vec!["serve"],
        vec!["search", "bronze", "--half-life-days", "0"],
        vec!["search", "bronze", "--half-life-days", "-2"],
        vec!["search", "bronze", "--half-life-days", "NaN"],
    ] {
        let out = Command::new(bin).args(&bad).output().unwrap();
        assert!(!out.status.success(), "expected failure for {bad:?}");
    }

    // Resident hint --stdin protocol: JSON string query + null refresh + updated query
    let mut hint = ChildGuard(
        Command::new(bin)
            .args(["hint", "--stdin", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut hin = hint.0.stdin.take().unwrap();
    let mut hout = BufReader::new(hint.0.stdout.take().unwrap());
    let mut ask = |raw: &str| {
        writeln!(hin, "{raw}").unwrap();
        hin.flush().unwrap();
        let mut line = String::new();
        hout.read_line(&mut line).unwrap();
        serde_json::from_str::<String>(&line).unwrap()
    };
    assert!(ask(r#""bronze gears""#).contains("bronze gears"));
    fs::write(
        root.join("ops.md"),
        "---\ntitle: Ops\n---\n- [gotcha] Titanium bearings require oil.\n",
    )
    .unwrap();
    assert_eq!(ask("null"), "");
    assert!(ask(r#""titanium bearings""#).contains("Titanium bearings"));
    drop(hin);
    assert!(hint.0.wait().unwrap().success());

    // CLI install / uninstall dry-run and --apply against isolated HOME
    let fake_home = tempfile::tempdir().unwrap();
    fs::write(fake_home.path().join(".claude.json"), "{}\n").unwrap();
    let dry = Command::new(bin)
        .arg("install")
        .env("HOME", fake_home.path())
        .output()
        .unwrap();
    assert!(dry.status.success());
    assert!(String::from_utf8(dry.stdout).unwrap().contains("dry run"));
    assert_eq!(
        fs::read_to_string(fake_home.path().join(".claude.json")).unwrap(),
        "{}\n"
    );

    let app = Command::new(bin)
        .args(["install", "--only", "claude,cursor", "--apply"])
        .env("HOME", fake_home.path())
        .output()
        .unwrap();
    assert!(app.status.success());
    let parsed: Value =
        serde_json::from_str(&fs::read_to_string(fake_home.path().join(".claude.json")).unwrap())
            .unwrap();
    assert_eq!(
        parsed["mcpServers"]["memka"]["url"],
        "http://127.0.0.1:8001/mcp"
    );
    assert!(fake_home.path().join(".claude.json.memka.bak").exists());

    let un = Command::new(bin)
        .args(["uninstall", "--only", "claude", "--apply"])
        .env("HOME", fake_home.path())
        .output()
        .unwrap();
    assert!(un.status.success());
    let parsed_un: Value =
        serde_json::from_str(&fs::read_to_string(fake_home.path().join(".claude.json")).unwrap())
            .unwrap();
    assert_eq!(parsed_un["mcpServers"], json!({}));
}
