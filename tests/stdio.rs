use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};
#[test]
fn mcp_wire_and_external_cli_freshness() {
    let root = std::env::temp_dir().join(format!("memka-stdio-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let bin = env!("CARGO_BIN_EXE_memka");
    let mut child = Command::new(bin)
        .args(["mcp", "--root"])
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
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
    send!("{bad");
    assert_eq!(read()["error"]["code"], -32700);
    send!(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})
    );
    assert_eq!(read()["result"]["serverInfo"]["name"], "memka");
    send!(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    send!(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let list = read();
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 5);
    assert!(list.to_string().len() <= 6144);
    macro_rules! tool{($name:expr,$args:expr)=>{{send!(json!({"jsonrpc":"2.0","id":"test","method":"tools/call","params":{"name":$name,"arguments":$args}}));let reply=read();assert_eq!(reply["id"],"test");let r=&reply["result"];assert_eq!(r["isError"],false,"{reply}");serde_json::from_str::<Value>(r["content"][0]["text"].as_str().unwrap()).unwrap()}}}
    let added = tool!(
        "mem_write",
        json!({"title":"Kestrel","content":"Kestrel uses sharded queues","tags":["ops"]})
    );
    let hits = tool!("mem_search", json!({"query":"Kestrel"}));
    assert_eq!(hits[0]["id"], added["path"]);
    let ok = Command::new(bin)
        .args(["add", "--root"])
        .arg(&root)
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
    assert!(child.wait().unwrap().success());
    fs::remove_dir_all(root).unwrap();
}
