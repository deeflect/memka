use memka::{Result, search::Options, store::Store, vault};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Write},
    path::Path,
};

fn tools() -> Value {
    let schema = |name: &str, desc: &str, props: Value, required: &[&str]| json!({"name":name,"description":desc,"inputSchema":{"type":"object","properties":props,"required":required,"additionalProperties":false}});
    let string = json!({"type":"string"});
    let number = json!({"type":"integer","minimum":0});
    let line = json!({"type":"integer","minimum":1});
    let flag = json!({"type":"boolean"});
    let tags = json!({"type":"array","items":string});
    json!({"tools":[
        schema("mem_search","Rank vault excerpts. Archived and superseded notes rank lower by default.",json!({"query":string,"project":string,"note_type":string,"include_superseded":flag,"top_k":number,"budget_tokens":number,"half_life_days":{"type":"number","exclusiveMinimum":0}}),&["query"]),
        schema("mem_read","Read by path, permalink, memory:// URI or title. Lines are 1-based inclusive within the selected section. Returns SHA-256.",json!({"identifier":string,"section":string,"start_line":line,"end_line":line,"max_tokens":number,"include_content":flag}),&["identifier"]),
        schema("mem_write","Create or replace a Markdown note by path or title and directory. Supersedes accepts a target identifier.",json!({"path":string,"title":string,"directory":string,"content":string,"tags":tags,"project":string,"status":{"enum":["current","superseded"]},"supersedes":string,"expected_checksum":string,"allow_secrets":flag}),&["content"]),
        schema("mem_edit","Edit a note. Use content for append, prepend or replace_section, find and replacement for find_replace, metadata for set_metadata.",json!({"identifier":string,"command":{"enum":["append","prepend","find_replace","replace_section","set_metadata","delete"]},"content":string,"section":string,"find":string,"replacement":string,"metadata":{"type":"object"},"expected_checksum":string,"allow_secrets":flag}),&["identifier","command"]),
        schema("mem_context","Follow incoming and outgoing links from identifier, or list projects or recent notes.",json!({"identifier":string,"command":{"enum":["projects","recent"]},"depth":{"type":"integer","minimum":1,"maximum":3},"limit":number}),&[])
    ]})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
    project: Option<String>,
    note_type: Option<String>,
    #[serde(default)]
    include_superseded: bool,
    top_k: Option<usize>,
    budget_tokens: Option<usize>,
    half_life_days: Option<f64>,
}
fn call(name: &str, args: Value, s: &mut Store) -> Result<Value> {
    match name {
        "mem_search" => {
            let a: Search = serde_json::from_value(args)?;
            let opt = Options {
                project: a.project,
                note_type: a.note_type,
                include_superseded: a.include_superseded,
                top_k: a.top_k.unwrap_or(10),
                half_life_days: a.half_life_days.map(super::days).transpose()?,
                ..Default::default()
            };
            s.refresh()?;
            let ix = s.index();
            let ranks = ix.search(&a.query, &opt, true);
            Ok(serde_json::to_value(
                ix.hits(&ranks, a.budget_tokens.unwrap_or(800)),
            )?)
        }
        "mem_read" => vault::read(s, serde_json::from_value(args)?),
        "mem_write" => vault::write(s, serde_json::from_value(args)?),
        "mem_edit" => vault::edit(s, serde_json::from_value(args)?),
        "mem_context" => {
            s.refresh()?;
            vault::context(&s.index().catalog, serde_json::from_value(args)?)
        }
        _ => Err("unknown tool".into()),
    }
}

pub fn protocol_version(version: &str) -> Option<&'static str> {
    ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"]
        .into_iter()
        .find(|v| *v == version)
}

pub fn parse_error() -> Value {
    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})
}

#[derive(Default)]
pub struct McpSession {
    pub version: Option<&'static str>,
}
impl McpSession {
    pub fn dispatch(&mut self, v: &Value, store: &mut Store) -> Option<Value> {
        let id = &v["id"];
        let error = |code: i32, msg: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}});
        let ok = |v: Value| json!({"jsonrpc":"2.0","id":id,"result":v});
        let Some(method) = v["method"].as_str().filter(|_| v["jsonrpc"] == "2.0") else {
            return Some(error(-32600, "Invalid Request"));
        };
        v.get("id")?;
        if !(id.is_string() || id.is_number()) {
            return Some(error(-32600, "Invalid request id"));
        }
        Some(match method {
            "initialize" => {
                let ver = v["params"]["protocolVersion"].as_str();
                if let Some(ver) = ver {
                    let version = protocol_version(ver).unwrap_or("2025-11-25");
                    self.version = Some(version);
                    ok(
                        json!({"protocolVersion":version,"serverInfo":{"name":"memka","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}}),
                    )
                } else {
                    error(-32602, "Missing protocolVersion")
                }
            }
            "ping" => ok(json!({})),
            _ if self.version.is_none() => error(-32002, "Initialize first"),
            "tools/list" => ok(tools()),
            "tools/call" => match v["params"]["name"].as_str() {
                Some(
                    name @ ("mem_search" | "mem_write" | "mem_edit" | "mem_read" | "mem_context"),
                ) => {
                    let result = call(
                        name,
                        v["params"]
                            .get("arguments")
                            .filter(|a| !a.is_null())
                            .cloned()
                            .unwrap_or_else(|| json!({})),
                        store,
                    );
                    match result {
                        Ok(value) => ok(
                            json!({"content":[{"type":"text","text":value.to_string()}],"isError":false}),
                        ),
                        Err(e) => {
                            let detail = json!({"code":e.downcast_ref::<vault::Failure>().map_or("request_error",|f|f.0),"message":e.to_string()});
                            ok(
                                json!({"content":[{"type":"text","text":detail.to_string()}],"structuredContent":detail,"isError":true}),
                            )
                        }
                    }
                }
                _ => error(-32602, "Unknown tool"),
            },
            _ => error(-32601, "Method not found"),
        })
    }
}

pub(crate) const LINE_LIMIT: usize = 4 << 20;

pub(crate) fn read_bounded_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    limit: usize,
) -> io::Result<Option<std::result::Result<(), ()>>> {
    buf.clear();
    let mut oversized = false;
    loop {
        let avail = match reader.fill_buf() {
            Ok(a) => a,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if avail.is_empty() {
            return if buf.is_empty() && !oversized {
                Ok(None)
            } else if oversized {
                Ok(Some(Err(())))
            } else {
                Ok(Some(Ok(())))
            };
        }
        let newline = avail.iter().position(|&b| b == b'\n');
        let chunk_len = newline.map_or(avail.len(), |i| i + 1);
        if !oversized {
            let take = newline.unwrap_or(avail.len());
            if buf.len() + take > limit {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&avail[..take]);
            }
        }
        reader.consume(chunk_len);
        if newline.is_some() {
            if !oversized && buf.ends_with(b"\r") {
                buf.pop();
            }
            return Ok(Some(if oversized { Err(()) } else { Ok(()) }));
        }
    }
}

pub fn serve(root: &Path) -> Result<()> {
    let mut store = Store::open(root, false)?;
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut session = McpSession::default();
    let mut buf = Vec::new();
    while let Some(status) = read_bounded_line(&mut stdin, &mut buf, LINE_LIMIT)? {
        let response = match status.ok().and_then(|()| std::str::from_utf8(&buf).ok()) {
            Some(line) => match serde_json::from_str(line) {
                Ok(req) => match session.dispatch(&req, &mut store) {
                    Some(response) => response,
                    None => continue,
                },
                Err(_) => parse_error(),
            },
            None => parse_error(),
        };
        serde_json::to_writer(&mut stdout, &response)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
    Ok(())
}
