mod watch;

use crate::{
    Result,
    ingest::{self, Memory},
    notes::{Catalog, Note},
    search::Index,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

type Stamp = (u64, u128, u64, i128);
type Manifest = BTreeMap<String, Stamp>;
const MAX_SNAPSHOT_BYTES: u64 = 512 << 20;
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

fn stamp(path: &Path) -> io::Result<Stamp> {
    let m = fs::metadata(path)?;
    let modified = m
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let ctime = i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec());
        Ok((m.len(), modified, m.ino(), ctime))
    }
    #[cfg(not(unix))]
    {
        Ok((m.len(), modified, 0, 0))
    }
}

fn open_private(path: &Path, read: bool, write: bool, create: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(read).write(write).create(create).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = opts.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid regular file {}", path.display()),
        ));
    }
    Ok(f)
}

fn manifest(root: &Path) -> Result<Manifest> {
    fn visit(root: &Path, dir: &Path, files: &mut Manifest) -> Result<()> {
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let path = entry.path();
            let ty = match entry.file_type() {
                Ok(t) => t,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if entry.file_name().to_string_lossy().starts_with('.') || ty.is_symlink() {
                continue;
            }
            if ty.is_dir() {
                visit(root, &path, files)?;
            } else if ty.is_file()
                && matches!(
                    path.extension()
                        .and_then(|v| v.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .as_str(),
                    "" | "md"
                        | "markdown"
                        | "txt"
                        | "eml"
                        | "email"
                        | "briefing"
                        | "log"
                        | "jsonl"
                        | "ndjson"
                )
            {
                match stamp(&path) {
                    Ok(st) => {
                        files.insert(
                            path.strip_prefix(root)?
                                .to_str()
                                .ok_or("non-UTF8 filename")?
                                .to_owned(),
                            st,
                        );
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }
    let mut files = Manifest::new();
    visit(root, root, &mut files)?;
    Ok(files)
}
fn read_sources(root: &Path, files: &mut Manifest) -> Result<(Vec<Memory>, Vec<Note>)> {
    let mut notes = Vec::new();
    let mut docs = Vec::new();
    let mut vanished = Vec::new();
    for (name, &(_, ts, _, _)) in files.iter() {
        let (records, note) = match ingest::load_note(root, name, (ts / 1_000_000_000) as i64) {
            Ok(loaded) => loaded,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|err| err.kind() == io::ErrorKind::NotFound) =>
            {
                vanished.push(name.clone());
                continue;
            }
            Err(e) => return Err(e),
        };
        let start = docs.len();
        docs.extend(records);
        if let Some(mut note) = note {
            note.docs = start..docs.len();
            notes.push(note);
        }
    }
    for name in vanished {
        files.remove(&name);
    }
    Ok((docs, notes))
}
pub fn read_corpus(root: &Path) -> Result<Vec<Memory>> {
    let mut files = manifest(root)?;
    Ok(read_sources(root, &mut files)?.0)
}

pub(crate) struct Locked {
    dir: PathBuf,
    _guard: File,
}
impl Locked {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        if !root.is_dir() {
            return Err(format!("missing memory directory {}", root.display()).into());
        }
        let dir = root.join(".memka");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err("invalid .memka directory".into());
        }
        for name in ["lock", "added.jsonl", "index.bin", "pending.json"] {
            if fs::symlink_metadata(dir.join(name)).is_ok_and(|m| !m.is_file()) {
                return Err(format!("invalid .memka/{name}").into());
            }
        }
        let guard = open_private(&dir.join("lock"), true, true, true)?;
        let deadline = Instant::now() + LOCK_TIMEOUT;
        let mut backoff = Duration::from_millis(5);
        loop {
            match guard.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "timed out waiting for .memka/lock",
                        )
                        .into());
                    }
                    thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_millis(50));
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        crate::vault::recover(root)?;
        Ok(Self { dir, _guard: guard })
    }
    fn journal(&self) -> Result<File> {
        let path = self.dir.join("added.jsonl");
        let existed = path.exists();
        let mut f = open_private(&path, true, true, true)?;
        if !existed {
            crate::sync_dir(&self.dir)?;
        }
        // A killed writer can leave one unterminated line. Earlier records are immutable.
        let end = f.seek(SeekFrom::End(0))?;
        if end > 0 {
            let mut end = end;
            let mut buf = [0; 4096];
            loop {
                let start = end.saturating_sub(buf.len() as u64);
                let len = (end - start) as usize;
                f.seek(SeekFrom::Start(start))?;
                f.read_exact(&mut buf[..len])?;
                if let Some(i) = buf[..len].iter().rposition(|b| *b == b'\n') {
                    if i + 1 < len || end != f.metadata()?.len() {
                        f.set_len(start + i as u64 + 1)?;
                    }
                    break;
                }
                if start == 0 {
                    f.set_len(0)?;
                    break;
                }
                end = start;
            }
        }
        Ok(f)
    }
}
pub fn append(
    root: &Path,
    text: String,
    tags: Vec<String>,
    source: Option<String>,
) -> Result<String> {
    append_checked(root, text, tags, source, false)
}
pub fn append_checked(
    root: &Path,
    text: String,
    tags: Vec<String>,
    source: Option<String>,
    allow_secrets: bool,
) -> Result<String> {
    for value in std::iter::once(&text)
        .chain(tags.iter())
        .chain(source.iter())
    {
        crate::vault::guard(value, allow_secrets)?;
    }
    if text.trim().is_empty() {
        return Err("text must be nonempty".into());
    }
    let state = Locked::open(root)?;
    let mut f = state.journal()?;
    let end = f.seek(SeekFrom::End(0))?;
    let id = format!("add-{end:x}");
    let memory = Memory {
        id: id.clone(),
        ts: crate::now(),
        text,
        tags,
        source: source.unwrap_or_else(|| "journal".into()),
    };
    let mut row = serde_json::to_vec(&memory)?;
    row.push(b'\n');
    f.write_all(&row)?;
    f.sync_data()?;
    Ok(id)
}

fn replay(mut f: File, start: u64, mut apply: impl FnMut(Memory)) -> Result<u64> {
    let end = f.metadata()?.len();
    if start > end {
        return Err("add journal is shorter than the index checkpoint".into());
    }
    if start < end {
        f.seek(SeekFrom::Start(start))?;
        for line in BufReader::new(f).lines() {
            apply(serde_json::from_str(&line?)?);
        }
    }
    Ok(end)
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    files: Manifest,
    offset: u64,
    fitted_docs: usize,
    index: Index,
}
impl Snapshot {
    fn replay_tail(&mut self, locked: &Locked) -> Result<bool> {
        let mut pending = vec![];
        let offset = replay(locked.journal()?, self.offset, |m| pending.push(m))?;
        if (self.index.docs.len() + pending.len()).saturating_sub(self.fitted_docs)
            >= (self.fitted_docs / 8).clamp(8, 512)
        {
            return Ok(true);
        }
        for m in pending {
            self.index.add(m);
        }
        self.offset = offset;
        Ok(false)
    }
    fn needs_rebuild(&mut self, locked: &Locked) -> bool {
        match self.replay_tail(locked) {
            Ok(rebuild) => rebuild,
            Err(e) => {
                eprintln!("memka: rebuilding snapshot after journal mismatch ({e})");
                true
            }
        }
    }
}
const HEADER: &[u8; 8] = b"MEMKA005";
pub struct Store {
    watch: Option<watch::Watch>,
    watched: bool,
    #[cfg(not(target_os = "linux"))]
    refresh_ttl: Duration,
    root: PathBuf,
    snap: Snapshot,
    generation: Stamp,
}
impl Store {
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
    pub fn index(&self) -> &Index {
        &self.snap.index
    }
    pub fn invalidate(&mut self) {
        self.watch = None;
    }
    pub fn open(root: &Path, force: bool) -> Result<Self> {
        let locked = Locked::open(root)?;
        Self::open_locked(root, force, &locked, None)
    }
    #[cfg(target_os = "linux")]
    pub fn open_watched(root: &Path) -> Result<Self> {
        // Arm before the initial scan so concurrent rsync operations cannot be missed.
        let watch = watch::Watch::new(root)
            .map_err(|e| {
                eprintln!("memka: inotify disabled ({e}); falling back to stat scans");
                e
            })
            .ok();
        let watched = watch.is_some();
        let mut store = Self::open(root, false)?;
        store.watch = watch;
        store.watched = watched;
        Ok(store)
    }
    #[cfg(not(target_os = "linux"))]
    pub fn open_watched(root: &Path) -> Result<Self> {
        Self::open_watched_with_ttl(root, watch::parse_refresh_env()?)
    }
    #[cfg(not(target_os = "linux"))]
    pub fn open_watched_with_ttl(root: &Path, ttl: Duration) -> Result<Self> {
        let mut store = Self::open(root, false)?;
        store.refresh_ttl = ttl;
        store.watch = watch::Watch::new(ttl);
        store.watched = store.watch.is_some();
        Ok(store)
    }
    fn try_load_snapshot(path: &Path, files: &Manifest) -> Option<Snapshot> {
        let f = match open_private(path, true, false, false) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(e) => {
                eprintln!("memka: rebuilding snapshot ({e})");
                return None;
            }
        };
        let len = match f.metadata() {
            Ok(m) if m.len() <= MAX_SNAPSHOT_BYTES => m.len() as usize,
            Ok(_) => {
                eprintln!("memka: rebuilding oversized snapshot");
                return None;
            }
            Err(e) => {
                eprintln!("memka: rebuilding snapshot ({e})");
                return None;
            }
        };
        if len < HEADER.len() {
            eprintln!("memka: rebuilding truncated snapshot");
            return None;
        }
        let mut buf = Vec::with_capacity(len);
        if let Err(e) = f.take(MAX_SNAPSHOT_BYTES + 1).read_to_end(&mut buf) {
            eprintln!("memka: rebuilding snapshot ({e})");
            return None;
        }
        if buf.len() as u64 > MAX_SNAPSHOT_BYTES {
            eprintln!("memka: rebuilding oversized snapshot");
            return None;
        }
        if buf.len() < HEADER.len() {
            eprintln!("memka: rebuilding truncated snapshot");
            return None;
        }
        let hdr = &buf[..HEADER.len()];
        if hdr != HEADER {
            if !matches!(hdr, b"MEMKA002" | b"MEMKA003" | b"MEMKA004") {
                eprintln!("memka: rebuilding snapshot with unrecognized header");
            }
            return None;
        }
        match postcard::from_bytes::<Snapshot>(&buf[HEADER.len()..]) {
            Ok(cached)
                if cached.files == *files && cached.fitted_docs <= cached.index.docs.len() =>
            {
                Some(cached)
            }
            Ok(_) => None,
            Err(e) => {
                eprintln!("memka: rebuilding corrupt snapshot ({e})");
                None
            }
        }
    }
    fn open_locked(
        root: &Path,
        force: bool,
        locked: &Locked,
        pre_manifest: Option<Manifest>,
    ) -> Result<Self> {
        let files = match pre_manifest {
            Some(m) => m,
            None => manifest(root)?,
        };
        let path = locked.dir.join("index.bin");
        let snap = if force {
            None
        } else {
            Self::try_load_snapshot(&path, &files)
        };
        let snap = match snap {
            Some(mut s) => {
                if s.needs_rebuild(locked) {
                    Self::build(root, &path, files, locked)?
                } else {
                    s
                }
            }
            None => Self::build(root, &path, files, locked)?,
        };
        Ok(Self {
            watch: None,
            watched: false,
            #[cfg(not(target_os = "linux"))]
            refresh_ttl: Duration::ZERO,
            root: root.to_owned(),
            snap,
            generation: stamp(&path)?,
        })
    }
    fn build(root: &Path, path: &Path, mut files: Manifest, locked: &Locked) -> Result<Snapshot> {
        let (mut docs, notes) = read_sources(root, &mut files)?;
        let offset = replay(locked.journal()?, 0, |m| docs.push(m))?;
        let mut index = Index::build(docs, true);
        index.catalog = Catalog::new(notes);
        let snap = Snapshot {
            files,
            offset,
            fitted_docs: index.docs.len(),
            index,
        };
        let mut tmp = tempfile::NamedTempFile::new_in(&locked.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        let mut w = BufWriter::new(tmp.as_file_mut());
        w.write_all(HEADER)?;
        postcard::to_io(&snap, &mut w)?;
        w.flush()?;
        w.get_ref().sync_all()?;
        drop(w);
        tmp.persist(path)?;
        crate::sync_dir(&locked.dir)?;
        Ok(snap)
    }
    pub fn refresh(&mut self) -> Result<()> {
        self.lock_fresh().map(drop)
    }
    pub(crate) fn lock_fresh(&mut self) -> Result<Locked> {
        let locked = Locked::open(&self.root)?;
        let path = locked.dir.join("index.bin");
        let generation_changed = match stamp(&path) {
            Ok(st) => st != self.generation,
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.into()),
        };
        let mut already_checked_journal = false;
        let mut must_rebuild = false;
        let watch = if self.watched {
            if let Some(watch) = self.watch.take()
                && !generation_changed
                && watch.clean()
            {
                already_checked_journal = true;
                if !self.snap.needs_rebuild(&locked) {
                    self.watch = Some(watch);
                    return Ok(locked);
                }
                must_rebuild = true;
            }
            #[cfg(target_os = "linux")]
            {
                // Re-arm the whole tree before scanning; a sync can move entire directories.
                match watch::Watch::new(&self.root) {
                    Ok(w) => Some(w),
                    Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                        self.watched = false;
                        eprintln!("memka: inotify unsupported ({e}); disabling watch");
                        None
                    }
                    Err(e) => {
                        eprintln!("memka: inotify re-arm failed ({e}); will retry");
                        None
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                watch::Watch::new(self.refresh_ttl)
            }
        } else {
            None
        };
        let files = manifest(&self.root)?;
        if generation_changed {
            let watched = self.watched;
            #[cfg(not(target_os = "linux"))]
            let refresh_ttl = self.refresh_ttl;
            *self = Self::open_locked(&self.root, false, &locked, Some(files))?;
            self.watched = watched;
            #[cfg(not(target_os = "linux"))]
            {
                self.refresh_ttl = refresh_ttl;
            }
        } else {
            let rebuild = must_rebuild
                || files != self.snap.files
                || (!already_checked_journal && self.snap.needs_rebuild(&locked));
            if rebuild {
                self.snap = Self::build(&self.root, &path, files, &locked)?;
                self.generation = stamp(&path)?;
            }
        }
        self.watch = watch;
        Ok(locked)
    }
}
