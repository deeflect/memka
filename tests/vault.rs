use memka::{
    Result,
    notes::{Catalog, Note, frontmatter},
    search::Options,
    store::Store,
    vault,
};
use serde_json::{Value, json};
use std::fs;

fn note(path: &str, raw: &str) -> Note {
    let (m, b) = frontmatter(raw).unwrap();
    Note::parse(path, &m, b, 0).unwrap()
}
#[test]
fn markdown_graph_and_metadata() {
    let raw = "---\r\ntitle: 'A: ship'\r\nproject: \r\ntags: [one, two]\r\ncreated: 2020-01-01\r\nmodified: 2021-05-01\r\n---\r\n- [decision] use this #foo\n- [ ] open\n- [x] done\n- [-] pending\n- [/] partial\n- [>] move\n- [?] unsure\n- [24:33.098] time\n- relates_to [[B]]\n- part_of [[q::C]]\n- reuses [[B]]\n- applies_to [[C|alias]]\n- supersedes [[B]]\nsee [[B#topic]] and [elsewhere](../q/c.md).\n```\n- [gotcha] example [[ignored]]\n```\n`[[ignored]]`";
    let a = note("p/a.md", raw);
    assert_eq!(a.title, "A: ship");
    assert_eq!(a.note_type, "note");
    assert_eq!(a.project, "p");
    assert!(a.inferred);
    assert_eq!(a.tags, ["one", "two"]);
    assert_eq!(a.created.as_deref(), Some("2020-01-01"));
    assert_eq!(a.timestamp, 1619827200);
    assert_eq!(a.observations.len(), 1);
    assert_eq!(a.observations[0].tags, ["foo"]);
    assert_eq!(a.links.len(), 7);
    let b = note(
        "p/b.md",
        "---\ntitle: B\npermalink: main/p/bee\n---\n[[q::C]]",
    );
    let c = note(
        "q/c.md",
        "---\ntitle: C\nbm_parse_semantics: false\n---\n- [gotcha] inline [[B]]",
    );
    assert!(c.observations.is_empty() && c.links.is_empty());
    let graph = Catalog::new(vec![a, b, c]);
    assert_eq!(graph.resolve("memory://main/p/bee").unwrap(), 1);
    assert_eq!(graph.resolve("memory://main/q/c.md").unwrap(), 2);
    assert_eq!(graph.neighbors[0], [1, 2]);
    assert_eq!(graph.edges[0].len(), 7);
    for kind in [
        "relates_to",
        "part_of",
        "supersedes",
        "reuses",
        "applies_to",
        "links_to",
    ] {
        assert!(graph.edges[0].iter().any(|(_, k)| k == kind));
    }
    let graph = Catalog::new(vec![note("p/x.md", "# Name"), note("q/x.md", "# Name")]);
    assert!(graph.resolve("Name").is_err());
    assert_eq!(graph.resolve("p::Name").unwrap(), 0);
}
fn write(s: &mut Store, a: Value) -> Result<Value> {
    vault::write(s, serde_json::from_value(a)?)
}
fn edit(s: &mut Store, a: Value) -> Result<Value> {
    vault::edit(s, serde_json::from_value(a)?)
}
fn read(s: &mut Store, a: Value) -> Value {
    vault::read(s, serde_json::from_value(a).unwrap()).unwrap()
}
fn code(e: Box<dyn std::error::Error + Send + Sync>) -> &'static str {
    e.downcast_ref::<vault::Failure>().unwrap().0
}

#[test]
fn protected_mutations_and_hints() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut s = Store::open(root, false)?;
    let a = write(
        &mut s,
        json!({"directory":"ops","title":"Deploy: A / B","content":"## Rule\n- [decision] use old wheels\n## End\nkept"}),
    )?;
    assert_eq!(a["path"], "ops/deploy-a-b.md");
    let second = write(
        &mut s,
        json!({"directory":"ops","title":"Deploy A B","content":"other"}),
    )?;
    assert_ne!(second["path"], a["path"]);
    assert_eq!(
        write(
            &mut s,
            json!({"directory":"ops","title":"Deploy A B","content":"revised"})
        )?["path"],
        second["path"]
    );
    let edited = edit(
        &mut s,
        json!({"identifier":a["path"],"command":"replace_section","section":"Rule","content":"- [decision] use brass","expected_checksum":a["checksum"]}),
    )?;
    assert_eq!(code(edit(&mut s,json!({"identifier":"Deploy: A / B","command":"delete","expected_checksum":a["checksum"]})).unwrap_err()),"checksum_conflict");
    let got = read(
        &mut s,
        json!({"identifier":"memory://main/ops/deploy-a-b","section":"Rule","start_line":1,"end_line":1}),
    );
    assert_eq!(got["content"], "- [decision] use brass\n");
    assert_eq!(got["checksum"], edited["checksum"]);
    assert!(
        read(
            &mut s,
            json!({"identifier":a["path"],"include_content":false})
        )
        .get("content")
        .is_none()
    );
    edit(
        &mut s,
        json!({"identifier":a["path"],"command":"prepend","content":"preface"}),
    )?;
    edit(
        &mut s,
        json!({"identifier":a["path"],"command":"find_replace","find":"preface","replacement":"intro"}),
    )?;
    write(
        &mut s,
        json!({"path":"ops/new.md","title":"New Rule","content":"- [gotcha] Deploy bronze wheels.","supersedes":a["path"]}),
    )?;
    let old = read(&mut s, json!({"identifier":a["path"]}));
    assert_eq!(old["status"], "superseded");
    let raw = old["content"].as_str().unwrap();
    assert!(raw.contains("by [[New Rule]]") && raw.contains("## End\nkept"));
    assert_eq!(
        s.index().hint("deploy wheels", None, 600),
        "[gotcha] Deploy bronze wheels.\n"
    );
    assert_eq!(s.index().hint("deploy", None, 4), "");
    let ctx = vault::context(
        &s.index().catalog,
        serde_json::from_value(json!({"identifier":"New Rule","depth":2}))?,
    )?;
    assert!(
        ctx["relations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["type"] == "supersedes")
    );
    let ops = Options {
        project: Some("ops".into()),
        note_type: Some("missing".into()),
        ..Default::default()
    };
    assert!(s.index().search("deploy", &ops, true).is_empty());
    let fake = format!("Bearer {}", "a".repeat(24));
    assert_eq!(
        code(
            edit(
                &mut s,
                json!({"identifier":"New Rule","command":"append","content":fake})
            )
            .unwrap_err()
        ),
        "secret_detected"
    );
    edit(
        &mut s,
        json!({"identifier":"New Rule","command":"append","content":fake,"allow_secrets":true}),
    )?;
    edit(
        &mut s,
        json!({"identifier":a["path"],"command":"set_metadata","metadata":{"locked":true}}),
    )?;
    for command in ["append", "delete", "set_metadata"] {
        assert_eq!(
            code(
                edit(
                    &mut s,
                    json!({"identifier":a["path"],"command":command,"metadata":{"locked":false}})
                )
                .unwrap_err()
            ),
            "locked"
        );
    }
    assert_eq!(
        code(write(&mut s, json!({"path":a["path"],"content":"overwrite"})).unwrap_err()),
        "locked"
    );
    assert_eq!(
        code(
            write(
                &mut s,
                json!({"path":"new.md","content":"attempt","supersedes":a["path"]})
            )
            .unwrap_err()
        ),
        "locked"
    );
    assert!(!root.join("new.md").exists());
    assert_eq!(
        code(write(&mut s, json!({"path":"../escape.md","content":"attempt"})).unwrap_err()),
        "invalid_path"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root, root.join("alias"))?;
        assert_eq!(
            code(write(&mut s, json!({"path":"alias/a.md","content":"attempt"})).unwrap_err()),
            "invalid_path"
        );
    }
    Ok(())
}

#[test]
fn concurrent_checksum_and_recovery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut first = Store::open(root, false)?;
    let a = write(&mut first, json!({"path":"a.md","content":"original"}))?;
    let mut second = Store::open(root, false)?;
    let mutate = |s: &mut Store| {
        edit(
            s,
            json!({"identifier":"a.md","command":"append","content":"once","expected_checksum":a["checksum"]}),
        )
    };
    let (x, y) = std::thread::scope(|scope| {
        let x = scope.spawn(|| mutate(&mut first));
        let y = mutate(&mut second);
        (x.join().unwrap(), y)
    });
    assert_ne!(x.is_ok(), y.is_ok());
    let before = read(&mut first, json!({"identifier":"a.md"}));
    let changes = json!([{"path":"b.md","before":null,"content":"new source"},{"path":"a.md","before":before["checksum"],"content":"superseded"}]);
    fs::write(root.join("b.md"), "new source")?;
    fs::write(root.join(".memka/pending.json"), changes.to_string())?;
    let mut s = Store::open(root, false)?;
    assert!(!root.join(".memka/pending.json").exists());
    assert_eq!(fs::read_to_string(root.join("a.md"))?, "superseded");
    let check = read(&mut s, json!({"identifier":"a.md"}))["checksum"].clone();
    edit(
        &mut s,
        json!({"identifier":"a.md","command":"delete","expected_checksum":check}),
    )?;
    assert!(!root.join("a.md").exists());
    Ok(())
}

#[test]
fn traversal_demotion_and_project_boost() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for (name, body) in [
        (
            "red/a.md",
            "---\ntitle: A\n---\n- part_of [[B]]\n- [decision] Choose red rivets.",
        ),
        (
            "blue/b.md",
            "---\ntitle: B\n---\n[[C]]\n- [decision] Choose blue rivets.",
        ),
        ("q/c.md", "# C\n[[D]]"),
        ("q/d.md", "# D"),
        (
            "archive/old.md",
            "---\ntitle: Legacy\n---\n- [gotcha] Legacy rivets.",
        ),
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, body)?;
    }
    let mut s = Store::open(root, false)?;
    let ix = s.index();
    for depth in 1..=3 {
        let ctx = vault::context(
            &ix.catalog,
            serde_json::from_value(json!({"identifier":"A","depth":depth}))?,
        )?;
        assert_eq!(ctx["notes"].as_array().unwrap().len(), depth + 1);
    }
    let scores = |include_superseded| {
        ix.search(
            "rivets",
            &Options {
                include_superseded,
                ..Default::default()
            },
            true,
        )
        .into_iter()
        .find(|(i, _)| ix.docs[*i].source.starts_with("archive/"))
        .unwrap()
        .1
    };
    assert!(scores(false) < scores(true));
    let hint = ix.hint("rivets", Some(std::path::Path::new("/work/blue")), 600);
    assert!(hint.starts_with("[decision] Choose blue rivets.") && !hint.contains("Legacy"));
    write(&mut s, json!({"path":"red/a.md","content":"replaced body"}))?;
    assert_eq!(read(&mut s, json!({"identifier":"A"}))["title"], "A");
    Ok(())
}

#[test]
fn credential_families_and_boundaries() {
    for prefix in [
        "sk_live_",
        "sk-proj-",
        "sk-ant-",
        "ghp_",
        "github_pat_",
        "xoxb-",
        "xoxa-",
        "xoxp-",
        "xoxr-",
        "xoxs-",
    ] {
        let fixture = format!("example {prefix}placeholder");
        assert_eq!(
            code(vault::guard(&fixture, false).unwrap_err()),
            "secret_detected"
        );
        assert!(vault::guard(&fixture, true).is_ok());
    }
    for fixture in [
        format!("AKIA{}", "Z".repeat(16)),
        format!("Bearer {}", "a".repeat(24)),
        format!("-----BEGIN {}-----", "RSA PRIVATE KEY"),
        format!("-----BEGIN {}-----", "PRIVATE KEY"),
    ] {
        assert!(vault::guard(&fixture, false).is_err());
    }
    assert!(
        vault::guard(
            &format!("AKIA{} Bearer {}", "Z".repeat(15), "a".repeat(23)),
            false
        )
        .is_ok()
    );
    // Case-insensitive Bearer, repeated horizontal whitespace, and base64 chars (+ / =)
    for fixture in [
        format!("bearer {}", "a".repeat(24)),
        format!("BEARER  {}", "b".repeat(24)),
        format!("Bearer\t{}", "c".repeat(24)),
        "Bearer abcd+efgh/ijkl=mnop12345678".into(),
    ] {
        assert_eq!(
            code(vault::guard(&fixture, false).unwrap_err()),
            "secret_detected"
        );
    }
}

#[test]
fn hardening_regressions_vault_and_notes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut s = Store::open(root, false)?;

    // 1. Whitespace filename stem with supersedes must return invalid_path, never panic
    write(&mut s, json!({"path":"ops/old.md","content":"old body"}))?;
    assert_eq!(
        code(
            write(
                &mut s,
                json!({"path":"ops/ .md","content":"new body","supersedes":"ops/old.md"})
            )
            .unwrap_err()
        ),
        "invalid_path"
    );

    // 2. Two-entry pending.json conflict must NOT write entry 0 before failing on entry 1
    let bad_pending = json!([
        {"path":"ops/partial.md","before":null,"content":"should not be created"},
        {"path":"ops/old.md","before":"stale-checksum","content":"overwritten"}
    ]);
    fs::write(root.join(".memka/pending.json"), bad_pending.to_string())?;
    assert_eq!(code(Store::open(root, false).err().unwrap()), "conflict");
    assert!(!root.join("ops/partial.md").exists());
    fs::remove_file(root.join(".memka/pending.json"))?;

    // 3. Heading ending in '#' (## C#) must match "C#" and not "C"
    write(
        &mut s,
        json!({"path":"lang/notes.md","content":"## C#\nUse spans.\n## Other\nDone."}),
    )?;
    let csharp = read(
        &mut s,
        json!({"identifier":"lang/notes.md","section":"C#"}),
    );
    assert_eq!(csharp["content"], "Use spans.\n");
    assert!(
        vault::read(
            &mut s,
            serde_json::from_value(json!({"identifier":"lang/notes.md","section":"C"}))?
        )
        .is_err()
    );

    // 4. Existing note with locked: null, bm_parse_semantics: null, status: draft remains editable
    fs::write(
        root.join("lang/draft.md"),
        "---\ntitle: Draft\nlocked: null\nbm_parse_semantics: null\nstatus: draft\ntags: [2026, ops]\n---\nBody",
    )?;
    edit(
        &mut s,
        json!({"identifier":"lang/draft.md","command":"append","content":"More"}),
    )?;
    let draft = read(&mut s, json!({"identifier":"lang/draft.md"}));
    assert!(draft["content"].as_str().unwrap().contains("More"));
    assert_eq!(draft["tags"], json!(["2026", "ops"]));
    // mem_write without status preserves inherited legacy status; explicit invalid status still fails
    write(&mut s, json!({"path":"lang/draft.md","content":"Rewritten body"}))?;
    assert_eq!(
        read(&mut s, json!({"identifier":"lang/draft.md"}))["status"],
        "draft"
    );
    assert_eq!(
        code(
            write(
                &mut s,
                json!({"path":"lang/draft.md","content":"Bad status","status":"draft"})
            )
            .unwrap_err()
        ),
        "invalid_status"
    );

    // 5. Note::parse: leading code fence comment skipped for title, inline ```code``` does not open fence,
    //    link with title attribute resolves, empty string tags filtered
    let parsed = note(
        "lang/parsed.md",
        "---\ntags: \"ops, , api\"\n---\n```sh\n# not a title\n```\n# \n# Actual Title\n```inline```\n- [decision] keep [Spec](notes.md \"Design Spec\")",
    );
    assert_eq!(parsed.title, "Actual Title");
    assert_eq!(parsed.tags, ["ops", "api"]);
    assert_eq!(parsed.observations.len(), 1);
    assert!(parsed.links.iter().any(|l| l.target == "notes.md" && l.relative));

    // 6. vault::context graph limit=0, limit=1, limit=2, command="projects", invalid depth
    for (p, body) in [
        ("g/a.md", "# GA\n[[GB]]"),
        ("g/b.md", "# GB\n[[GC]]"),
        ("g/c.md", "# GC\n[[GD]]"),
        ("g/d.md", "# GD"),
    ] {
        let full = root.join(p);
        fs::create_dir_all(full.parent().unwrap())?;
        fs::write(full, body)?;
    }
    s.refresh()?;
    let cat = &s.index().catalog;
    let lim0 = vault::context(cat, serde_json::from_value(json!({"identifier":"GA","limit":0}))?)?;
    assert_eq!(lim0["notes"].as_array().unwrap().len(), 0);
    assert_eq!(lim0["truncated"], true);
    let lim1 = vault::context(cat, serde_json::from_value(json!({"identifier":"GA","limit":1}))?)?;
    assert_eq!(lim1["notes"].as_array().unwrap().len(), 1);
    assert_eq!(lim1["truncated"], true);
    let lim2 = vault::context(
        cat,
        serde_json::from_value(json!({"identifier":"GA","depth":3,"limit":2}))?,
    )?;
    assert_eq!(lim2["notes"].as_array().unwrap().len(), 2);
    assert_eq!(lim2["truncated"], true);
    let projects = vault::context(cat, serde_json::from_value(json!({"command":"projects"}))?)?;
    assert!(projects["g"].as_u64().unwrap() >= 4);
    assert!(
        vault::context(cat, serde_json::from_value(json!({"identifier":"GA","depth":0}))?).is_err()
    );
    assert!(
        vault::context(cat, serde_json::from_value(json!({"identifier":"GA","depth":4}))?).is_err()
    );

    // 7. vault::read max_tokens slices UTF-8 safely
    write(&mut s, json!({"path":"lang/emoji.md","content":"hello 🥥 world"}))?;
    let bounded = read(
        &mut s,
        json!({"identifier":"lang/emoji.md","max_tokens":4}),
    );
    assert_eq!(bounded["truncated"], true);
    assert!(bounded["content"].as_str().unwrap().len() <= 16);

    Ok(())
}

#[test]
fn wikilink_changes_one_hop_search_score() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("a.md"),
        "---\ntitle: Anchor\n---\nquuxneedle protocol\n- reuses [[remote-target]]",
    )?;
    fs::write(
        dir.path().join("b.md"),
        "---\npermalink: remote-target\n---\nbronze wheels",
    )?;
    let s = Store::open(dir.path(), false)?;
    let plain = memka::search::Index::build(memka::store::read_corpus(dir.path())?, true);
    let score = |ix: &memka::search::Index| {
        ix.search("quuxneedle", &Options::default(), true)
            .into_iter()
            .find(|(i, _)| ix.docs[*i].source == "b.md")
            .map_or(0., |(_, score)| score)
    };
    assert!(score(s.index()) > score(&plain));
    Ok(())
}
