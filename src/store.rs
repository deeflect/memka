#[cfg(target_os = "linux")]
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
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

type Manifest = BTreeMap<String, (u64, u128)>;
fn stamp(path: &Path) -> Result<(u64, u128)> {
    let m = fs::metadata(path)?;
    Ok((
        m.len(),
        m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos(),
    ))
}
fn manifest(root: &Path) -> Result<Manifest> {
    fn visit(root: &Path, dir: &Path, files: &mut Manifest) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let ty = entry.file_type()?;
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
                files.insert(
                    path.strip_prefix(root)?
                        .to_str()
                        .ok_or("non-UTF8 filename")?
                        .to_owned(),
                    stamp(&path)?,
                );
            }
        }
        Ok(())
    }
    let mut files = Manifest::new();
    visit(root, root, &mut files)?;
    Ok(files)
}
fn read_sources(root: &Path, files: &Manifest) -> Result<(Vec<Memory>, Vec<Note>)> {
    let mut notes = Vec::new();
    let mut docs = Vec::new();
    for (name, &(_, ts)) in files {
        let (records, note) = ingest::load_note(root, name, (ts / 1_000_000_000) as i64)?;
        let start = docs.len();
        docs.extend(records);
        if let Some(mut note) = note {
            note.docs = start..docs.len();
            notes.push(note);
        }
    }
    Ok((docs, notes))
}
pub fn read_corpus(root: &Path) -> Result<Vec<Memory>> {
    Ok(read_sources(root, &manifest(root)?)?.0)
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
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("lock"))?;
        guard.lock()?;
        crate::vault::recover(root)?;
        Ok(Self { dir, _guard: guard })
    }
    fn journal(&self) -> Result<File> {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.dir.join("added.jsonl"))?;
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
        if self.index.docs.len() + pending.len() - self.fitted_docs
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
}
const HEADER: &[u8; 8] = b"MEMKA004";
pub struct Store {
    #[cfg(target_os = "linux")]
    watch: Option<watch::Watch>,
    root: PathBuf,
    snap: Snapshot,
    generation: (u64, u128),
}
impl Store {
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
    pub fn index(&self) -> &Index {
        &self.snap.index
    }
    pub fn open(root: &Path, force: bool) -> Result<Self> {
        let locked = Locked::open(root)?;
        Self::open_locked(root, force, &locked)
    }
    #[cfg(target_os = "linux")]
    pub fn open_watched(root: &Path) -> Result<Self> {
        // Arm before the initial scan so concurrent rsync operations cannot be missed.
        let watch = watch::Watch::new(root).ok();
        let mut store = Self::open(root, false)?;
        store.watch = watch;
        Ok(store)
    }
    fn open_locked(root: &Path, force: bool, locked: &Locked) -> Result<Self> {
        let files = manifest(root)?;
        let path = locked.dir.join("index.bin");
        let mut snap = None;
        if !force && path.exists() {
            let mut r = BufReader::new(File::open(&path)?);
            let mut hdr = [0; 8];
            r.read_exact(&mut hdr)?;
            if &hdr == HEADER {
                let cached: Snapshot = bincode::deserialize_from(r)?;
                if cached.files == files {
                    snap = Some(cached);
                }
            } else if &hdr != b"MEMKA002" && &hdr != b"MEMKA003" {
                return Err("unsupported snapshot format; run memka index".into());
            }
        }
        let snap = match snap {
            Some(mut s) => {
                if s.replay_tail(locked)? {
                    Self::build(root, &path, files, locked)?
                } else {
                    s
                }
            }
            None => Self::build(root, &path, files, locked)?,
        };
        Ok(Self {
            #[cfg(target_os = "linux")]
            watch: None,
            root: root.to_owned(),
            snap,
            generation: stamp(&path)?,
        })
    }
    fn build(root: &Path, path: &Path, files: Manifest, locked: &Locked) -> Result<Snapshot> {
        let (mut docs, notes) = read_sources(root, &files)?;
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
        let mut w = BufWriter::new(tmp.as_file_mut());
        w.write_all(HEADER)?;
        bincode::serialize_into(&mut w, &snap)?;
        w.flush()?;
        w.get_ref().sync_all()?;
        drop(w);
        tmp.persist(path)?;
        Ok(snap)
    }
    pub fn refresh(&mut self) -> Result<()> {
        self.lock_fresh().map(drop)
    }
    pub(crate) fn lock_fresh(&mut self) -> Result<Locked> {
        let locked = Locked::open(&self.root)?;
        let path = locked.dir.join("index.bin");
        let generation_changed = stamp(&path)? != self.generation;
        #[cfg(target_os = "linux")]
        let watch = if let Some(watch) = self.watch.take() {
            if !generation_changed && watch.clean() && !self.snap.replay_tail(&locked)? {
                self.watch = Some(watch);
                return Ok(locked);
            }
            // Re-arm the whole tree before scanning; a sync can move entire directories.
            watch::Watch::new(&self.root).ok()
        } else {
            None
        };
        let files = manifest(&self.root)?;
        if generation_changed {
            *self = Self::open_locked(&self.root, false, &locked)?;
        } else if files != self.snap.files || self.snap.replay_tail(&locked)? {
            self.snap = Self::build(&self.root, &path, files, &locked)?;
            self.generation = stamp(&path)?;
        }
        #[cfg(target_os = "linux")]
        {
            self.watch = watch;
        }
        Ok(locked)
    }
}
