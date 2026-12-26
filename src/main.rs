mod http;
mod install;
mod mcp;
use memka::{
    Result,
    search::Options,
    store::{Store, append_checked},
};
use std::{
    io::{self, Write},
    path::PathBuf,
};

const USAGE: &str = "memka index <dir> | --root DIR\nmemka add --text TEXT [--tag TAG]... [--source SOURCE] [--allow-secrets] [--root DIR]\nmemka search QUERY [--top-k N] [--budget-tokens N] [--half-life-days DAYS] [--project PROJECT] [--note-type TYPE] [--include-superseded] [--json] [--root DIR]\nmemka hint PROMPT|--stdin [--cwd DIR] [--budget-bytes N] [--root DIR]  (--stdin: JSON string per line, or null to refresh)\nmemka mcp [--root DIR]\nmemka serve --root DIR [--bind 127.0.0.1:8001]\nmemka install [--url http://127.0.0.1:8001/mcp] [--only claude,codex,cursor,agy,opencode] [--apply]\nmemka uninstall [--only claude,codex,cursor,agy,opencode] [--apply]\nmemka --version | --notice | --help";
fn days(value: f64) -> Result<f64> {
    if value.is_finite() && value > 0. {
        Ok(value)
    } else {
        Err("half-life must be positive and finite".into())
    }
}
fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_else(|| "--help".into());
    if matches!(cmd.as_str(), "--help" | "-h" | "help") {
        println!("{USAGE}");
        return Ok(());
    }
    if cmd == "--notice" {
        print!("{}", include_str!("../NOTICE"));
        return Ok(());
    }
    if cmd == "--version" {
        println!("memka {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let mut bind = String::from("127.0.0.1:8001");
    let mut root: Option<PathBuf> = None;
    let mut opt = Options::default();
    let mut budget = 800;
    let mut json = false;
    let mut query = None;
    let mut text = None;
    let mut tags = vec![];
    let mut source = None;
    let mut cwd = std::env::current_dir().ok();
    let mut bytes = 600;
    let mut allow = false;
    let mut url = String::from(install::DEFAULT_URL);
    let mut only = vec![];
    let mut apply = false;
    if cmd == "index" {
        let arg = args.next().ok_or("index needs a directory")?;
        root = Some(if arg == "--root" {
            args.next().ok_or("missing root")?.into()
        } else {
            arg.into()
        });
    }
    if cmd == "search" || cmd == "hint" {
        query = Some(args.next().ok_or("expected a query")?);
    }
    while let Some(arg) = args.next() {
        let mut val = || {
            args.next()
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match (cmd.as_str(), arg.as_str()) {
            ("serve", "--bind") => bind = val()?,
            ("serve" | "search" | "mcp" | "add" | "hint", "--root") => root = Some(val()?.into()),
            ("search", "--top-k") => opt.top_k = val()?.parse()?,
            ("search", "--budget-tokens") => budget = val()?.parse()?,
            ("search", "--half-life-days") => opt.half_life_days = Some(days(val()?.parse()?)?),
            ("search", "--json") => json = true,
            ("search", "--include-superseded") => opt.include_superseded = true,
            ("search", "--project") => opt.project = Some(val()?),
            ("search", "--note-type") => opt.note_type = Some(val()?),
            ("hint", "--cwd") => cwd = Some(val()?.into()),
            ("hint", "--budget-bytes") => bytes = val()?.parse()?,
            ("add", "--allow-secrets") => allow = true,
            ("add", "--text") => text = Some(val()?),
            ("add", "--tag") => tags.push(val()?),
            ("add", "--source") => source = Some(val()?),
            ("install", "--url") => url = val()?,
            ("install" | "uninstall", "--only") => only.push(val()?),
            ("install" | "uninstall", "--apply") => apply = true,
            _ => return Err(format!("unexpected argument {arg}\n{USAGE}").into()),
        }
    }
    let root = match root {
        Some(root) => root,
        None if cmd == "serve" => return Err("serve needs --root DIR".into()),
        None => PathBuf::from("."),
    };
    match cmd.as_str() {
        "index" => {
            let s = Store::open(&root, true)?;
            println!(
                "Indexed {} memories (SVD rank {})",
                s.index().docs.len(),
                s.index().rank()
            );
        }
        "add" => println!(
            "{}",
            append_checked(&root, text.ok_or("add needs --text")?, tags, source, allow)?
        ),
        "search" => {
            let s = Store::open(&root, false)?;
            let ix = s.index();
            let ranks = ix.search(&query.unwrap(), &opt, true);
            let hits = ix.hits(&ranks, budget);
            if json {
                println!("{}", serde_json::to_string(&hits)?);
            } else {
                for h in hits {
                    println!("[{}] {}  {:.3}\n{}\n", h.id, h.source, h.score, h.text);
                }
            }
        }
        "hint" => {
            let mut s = Store::open(&root, false)?;
            let query = query.unwrap();
            if query == "--stdin" {
                let mut stdin = io::stdin().lock();
                let mut stdout = io::stdout().lock();
                let mut buf = Vec::new();
                while let Some(status) =
                    mcp::read_bounded_line(&mut stdin, &mut buf, mcp::LINE_LIMIT)?
                {
                    let line = match status {
                        Ok(()) => std::str::from_utf8(&buf)?,
                        Err(()) => return Err("stdin line exceeds 4 MiB limit".into()),
                    };
                    let prompt: Option<String> = serde_json::from_str(line)?;
                    let hint = if let Some(prompt) = prompt {
                        s.index().hint(&prompt, cwd.as_deref(), bytes)
                    } else {
                        s.refresh()?;
                        String::new()
                    };
                    serde_json::to_writer(&mut stdout, &hint)?;
                    stdout.write_all(b"\n")?;
                    stdout.flush()?;
                }
            } else {
                print!("{}", s.index().hint(&query, cwd.as_deref(), bytes));
            }
        }
        "serve" => http::serve(&root, &bind)?,
        "mcp" => mcp::serve(&root)?,
        "install" => install::run_cli(
            install::Action::Install,
            &url,
            &only,
            apply,
            &mut io::stdout().lock(),
        )?,
        "uninstall" => install::run_cli(
            install::Action::Uninstall,
            &url,
            &only,
            apply,
            &mut io::stdout().lock(),
        )?,
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("memka: {e}");
        std::process::exit(1);
    }
}
