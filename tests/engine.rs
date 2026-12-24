use memka::{
    ingest::{Memory, entities, tokens},
    search::{Index, Options},
    store::{Store, append, read_corpus},
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "memka-{}-{}",
            process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn m(id: &str, text: &str, ts: i64) -> Memory {
    Memory {
        id: id.into(),
        text: text.into(),
        ts,
        tags: vec![],
        source: "".into(),
    }
}
fn first(s: &Store, q: &str) -> String {
    let ix = s.index();
    ix.docs[ix.search(q, &Options::default(), true)[0].0]
        .text
        .clone()
}

#[test]
fn underline_headings_and_extensionless_binary_files() {
    let d = Dir::new();
    fs::write(
        d.0.join("notes.md"),
        "Overview\n========\nBody.\n\nDecision\n--------\nApproved.",
    )
    .unwrap();
    fs::write(d.0.join("mail"), "From @fern").unwrap();
    fs::write(d.0.join("program"), [0xff, 0, 1]).unwrap();
    let docs = read_corpus(&d.0).unwrap();
    assert_eq!(docs.len(), 3);
    assert!(
        docs.iter()
            .any(|m| m.text == "Decision\n--------\nApproved.")
    );
}
#[test]
fn structural_formats_and_entities() {
    let d = Dir::new();
    fs::write(
        d.0.join("notes.md"),
        "Intro\n# First\n```sh\n# no heading\n```\n## Second\nDone",
    )
    .unwrap();
    fs::write(
        d.0.join("brief.eml"),
        "Subject: Build\nFrom: @io\n\nShip today.",
    )
    .unwrap();
    fs::write(d.0.join("events.jsonl"),r##"{"id":"m1","ts":"2024-03-02T08:00:00+03:00","text":"@fern manages Kestrel CoreKernel build-api `two words` ./src/lib.rs https://vesper.example/ui link.io on 2024-03-01T08:00:00Z #roadmap","tags":["Ops"]}"##).unwrap();
    let a = read_corpus(&d.0).unwrap();
    assert_eq!(a.len(), 6);
    assert!(
        a.iter()
            .any(|m| m.text.contains("First") && m.text.contains("# no heading"))
    );
    let e = entities(a.iter().find(|m| m.id == "m1").unwrap());
    for v in [
        "@fern",
        "kestrel",
        "corekernel",
        "build-api",
        "two words",
        "./src/lib.rs",
        "https://vesper.example/ui",
        "vesper.example",
        "link.io",
        "2024-03-01",
        "2024-03-02",
        "2024-03-01t08:00:00z",
        "ops",
        "roadmap",
    ] {
        assert!(e.iter().any(|x| x == v), "missing {v}");
    }
    let t = tokens("XMLHttpClient snake_case kebab-case");
    for v in [
        "xml",
        "http",
        "client",
        "snake_case",
        "snake",
        "case",
        "kebab",
    ] {
        assert!(t.iter().any(|x| x == v));
    }
}
#[test]
fn live_edits_deletes_and_failed_parse_recover() {
    let d = Dir::new();
    let path = d.0.join("a.md");
    fs::write(&path, "# Stale").unwrap();
    let mut s = Store::open(&d.0, false).unwrap();
    fs::write(&path, "# Replacement").unwrap();
    s.refresh().unwrap();
    assert_eq!(first(&s, "replacement"), "# Replacement");
    fs::remove_file(path).unwrap();
    let source = d.0.join("bad.jsonl");
    fs::write(&source, "broken").unwrap();
    assert!(s.refresh().is_err());
    assert_eq!(s.index().docs.len(), 1);
    fs::remove_file(source).unwrap();
    s.refresh().unwrap();
    assert!(s.index().docs.is_empty());
}
#[test]
fn journal_concurrency_partial_write_and_refit() {
    let d = Dir::new();
    let mut s = Store::open(&d.0, false).unwrap();
    let snapshot = d.0.join(".memka/index.bin");
    let before = fs::read(&snapshot).unwrap();
    append(&d.0, "First Atlas note".into(), vec![], None).unwrap();
    s.refresh().unwrap();
    assert_eq!(first(&s, "atlas"), "First Atlas note");
    assert_eq!(before, fs::read(&snapshot).unwrap());
    fs::OpenOptions::new()
        .append(true)
        .open(d.0.join(".memka/added.jsonl"))
        .unwrap()
        .write_all(b"{partial")
        .unwrap();
    std::thread::scope(|scope| {
        for i in 0..16 {
            let root = &d.0;
            scope.spawn(move || {
                let families = [
                    "Atlas playback sound",
                    "Cedar dashboard revenue",
                    "Vista canvas renderer",
                ];
                append(root, format!("{} {i}", families[i % 3]), vec![], None).unwrap();
            });
        }
    });
    s.refresh().unwrap();
    s.refresh().unwrap();
    assert_eq!(s.index().docs.len(), 17);
    assert!(s.index().rank() > 0);
    let ids: std::collections::HashSet<_> = s.index().docs.iter().map(|m| &m.id).collect();
    assert_eq!(ids.len(), 17);
    assert_eq!(Store::open(&d.0, false).unwrap().index().docs.len(), 17);
}
#[test]
fn graph_recency_and_utf8_budget() {
    let ix = Index::build(
        vec![
            m("anchor", "Moraine handoff to @cora", 0),
            m("decision", "@cora picked the brass hinge", 90000),
            m("other", "quarks orbit", 230000),
        ],
        true,
    );
    let r = ix.search("Moraine", &Options::default(), true);
    assert!(r.iter().position(|x| x.0 == 1).is_some_and(|p| p < 2));
    let r = ix.search("Moraine", &Options::default(), false);
    assert_eq!(r.len(), 1);
    let ix = Index::build(
        vec![m("old", "apricot 🥥", 0), m("new", "apricot 🥥", 1_000_000)],
        true,
    );
    let opt = Options {
        half_life_days: Some(1.),
        now: 1_000_000,
        ..Default::default()
    };
    assert_eq!(ix.search("apricot", &opt, true)[0].0, 1);
    let hits = ix.hits(&[(0, 1.), (1, 1.)], 2);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].text, "apricot ");
    assert!(ix.hits(&[(0, 1.)], 0).is_empty());
}
#[test]
fn deterministic_fit_search_and_snapshot() {
    let d = Dir::new();
    let mut input = String::new();
    for i in 0..50 {
        let text = [
            "falcon air speed",
            "avionics falcon speed",
            "berries cedar forest",
            "orchard cedar harvest",
            "audio music melody",
        ][i % 5];
        input += &format!("{{\"text\":\"{text}\",\"ts\":1000,\"id\":\"m{i}\"}}\n");
    }
    fs::write(d.0.join("notes.jsonl"), input).unwrap();
    fn run(root: &Path) -> (Vec<u8>, Vec<(usize, f32)>) {
        let s = Store::open(root, true).unwrap();
        assert!(s.index().rank() >= 2);
        (
            fs::read(root.join(".memka/index.bin")).unwrap(),
            s.index().search("avionics", &Options::default(), true),
        )
    }
    assert_eq!(run(&d.0), run(&d.0));
}
#[test]
fn semantic_only_retrieval_uses_fitted_context() {
    let docs = [
        "orchard",
        "pippin orchard apple",
        "pippin apple",
        "traffic",
        "junction traffic queue",
        "junction queue",
        "siren",
        "siren alarm bell",
        "bell alarm",
    ]
    .iter()
    .enumerate()
    .map(|(i, t)| m(&i.to_string(), t, 0))
    .collect();
    let ix = Index::build(docs, true);
    let opt = Options::default();
    let semantic = ix.search("pippin", &opt, true);
    assert!(semantic.iter().take(5).any(|x| x.0 == 0));
    assert!(ix.search("pippin", &opt, false).iter().all(|x| x.0 != 0));
}

#[test]
fn unseen_synonym_search_survives_upgrade_and_journal_replay() {
    let d = Dir::new();
    fs::write(d.0.join("garden.txt"), "The gardener planted roses.").unwrap();
    let target = append(
        &d.0,
        "The physician examined a patient.".into(),
        vec![],
        None,
    )
    .unwrap();
    // v2 snapshots were disposable caches. The authoritative journal must be replayed.
    fs::write(d.0.join(".memka/index.bin"), b"MEMKA002").unwrap();
    for _ in 0..2 {
        let store = Store::open(&d.0, false).unwrap();
        let ix = store.index();
        assert_eq!(ix.rank(), 0);
        assert!(ix.search("doctor", &Options::default(), false).is_empty());
        assert_eq!(
            ix.docs[ix.search("doctor", &Options::default(), true)[0].0].id,
            target
        );
    }
    let mut store = Store::open(&d.0, false).unwrap();
    append(&d.0, "A locomotive pulled freight.".into(), vec![], None).unwrap();
    store.refresh().unwrap();
    assert_eq!(
        first(&store, "railway train"),
        "A locomotive pulled freight."
    );
}

#[test]
fn corrupt_or_deleted_snapshot_rebuilds_cleanly() {
    let d = Dir::new();
    fs::write(d.0.join("a.md"), "# Quartz crystal").unwrap();
    append(&d.0, "Amber resin".into(), vec![], None).unwrap();
    let mut s = Store::open(&d.0, false).unwrap();
    assert_eq!(s.index().docs.len(), 2);

    let snap = d.0.join(".memka/index.bin");
    for corrupt in [
        &b""[..],
        &b"MEMKA"[..],
        &b"MEMKA005bad-payload"[..],
        &b"MEMKA999"[..],
    ] {
        fs::write(&snap, corrupt).unwrap();
        let reopened = Store::open(&d.0, false).unwrap();
        assert_eq!(reopened.index().docs.len(), 2);
    }

    fs::remove_file(&snap).unwrap();
    s.refresh().unwrap();
    assert!(snap.exists());
    assert_eq!(s.index().docs.len(), 2);

    // Resident Store must recover cleanly if added.jsonl is externally truncated below offset
    append(&d.0, "Extra entry".into(), vec![], None).unwrap();
    s.refresh().unwrap();
    assert_eq!(s.index().docs.len(), 3);
    fs::write(d.0.join(".memka/added.jsonl"), "").unwrap();
    s.refresh().unwrap();
    assert_eq!(s.index().docs.len(), 1);

    // ingest::load_note rejects path traversal and absolute paths
    assert!(memka::ingest::load_note(&d.0, "../escape.md", 0).is_err());
    assert!(memka::ingest::load_note(&d.0, "/etc/passwd", 0).is_err());
}

#[test]
fn extensionless_format_names_and_fence_parity() {
    let d = Dir::new();
    fs::write(d.0.join("jsonl"), "plain text inside file named jsonl").unwrap();
    fs::write(d.0.join("md"), "plain text inside file named md").unwrap();
    // Non-ASCII NBSP after closing fence must leave fence open in both ingest and Note::parse
    fs::write(
        d.0.join("fence.md"),
        "Intro\n```\ncode\n```\u{00a0}\n# Still inside fence\n",
    )
    .unwrap();
    let docs = read_corpus(&d.0).unwrap();
    assert!(docs.iter().any(|m| m.source == "jsonl"));
    assert!(docs.iter().any(|m| m.source == "md"));
    let fence_docs: Vec<_> = docs.iter().filter(|m| m.source == "fence.md").collect();
    assert_eq!(fence_docs.len(), 1);
}

#[cfg(unix)]
#[test]
fn unix_inode_change_permissions_and_symlink_guards() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let d = Dir::new();
    let memka_dir = d.0.join(".memka");
    fs::create_dir(&memka_dir).unwrap();
    fs::set_permissions(&memka_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(d.0.join("note.md"), "alpha").unwrap();
    let mut s = Store::open(&d.0, false).unwrap();
    append(&d.0, "private journal entry".into(), vec![], None).unwrap();

    // Private .memka files get 0o600 even when .memka pre-existed with 0o755
    for name in ["lock", "added.jsonl", "index.bin"] {
        let mode = fs::metadata(memka_dir.join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, ".memka/{name} leaked group/other permissions");
    }

    // Same-length atomic replacement (new inode) with identical mtime must trigger refresh
    let orig_mtime = fs::metadata(d.0.join("note.md")).unwrap().modified().unwrap();
    let tmp = d.0.join(".swap");
    fs::write(&tmp, "omega").unwrap();
    fs::File::options()
        .write(true)
        .open(&tmp)
        .unwrap()
        .set_modified(orig_mtime)
        .unwrap();
    fs::rename(&tmp, d.0.join("note.md")).unwrap();
    s.refresh().unwrap();
    assert_eq!(first(&s, "omega"), "omega");

    // Symlinked .memka/added.jsonl must be rejected without touching the target
    let outside = d.0.join("outside.txt");
    fs::write(&outside, "untouched").unwrap();
    fs::remove_file(memka_dir.join("added.jsonl")).unwrap();
    symlink(&outside, memka_dir.join("added.jsonl")).unwrap();
    assert!(Store::open(&d.0, false).is_err());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "untouched");
}
