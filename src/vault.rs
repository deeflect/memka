use crate::{
    Result,
    notes::{Catalog, Fence, Mapping, Note, checksum, field, frontmatter, markdown, slug},
    store::Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, OpenOptions},
    io::{Read as _, Write},
    ops::Range,
    path::{Component, Path, PathBuf},
};

#[derive(Debug)]
pub struct Failure(pub &'static str, pub &'static str);
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for Failure {}
fn fail<T>(code: &'static str, message: &'static str) -> Result<T> {
    Err(Box::new(Failure(code, message)))
}

pub fn guard(text: &str, allow: bool) -> Result<()> {
    if allow {
        return Ok(());
    }
    let prefixes = [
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
    ];
    if prefixes.iter().any(|p| text.contains(p))
        || text.match_indices("AKIA").any(|(i, _)| {
            text.as_bytes().get(i + 4..i + 20).is_some_and(|s| {
                s.iter()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
            })
        })
        || text.lines().any(|l| {
            l.split_once("-----BEGIN ").is_some_and(|(_, s)| {
                s.starts_with("PRIVATE KEY-----") || s.contains(" PRIVATE KEY-----")
            })
        })
        || has_bearer_token(text)
    {
        return fail(
            "secret_detected",
            "content resembles a live credential; allow_secrets is required",
        );
    }
    Ok(())
}

fn has_bearer_token(text: &str) -> bool {
    let b = text.as_bytes();
    let mut i = 0;
    while i + 7 <= b.len() {
        if b[i..i + 6].eq_ignore_ascii_case(b"bearer") && matches!(b[i + 6], b' ' | b'\t') {
            let mut j = i + 6;
            while j < b.len() && matches!(b[j], b' ' | b'\t') {
                j += 1;
            }
            let token_len = b[j..]
                .iter()
                .take_while(|&&c| c.is_ascii_alphanumeric() || b"._-+/=".contains(&c))
                .take(24)
                .count();
            if token_len == 24 {
                return true;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

fn read_no_follow(path: &Path) -> std::io::Result<String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut f = opts.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut s = String::new();
    f.read_to_string(&mut s)?;
    Ok(s)
}

fn safe_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let stem_blank = Path::new(relative)
        .file_stem()
        .and_then(|s| s.to_str())
        .is_none_or(|s| s.trim().is_empty());
    if !markdown(relative)
        || stem_blank
        || relative
            .split('/')
            .any(|p| p.is_empty() || p.starts_with('.'))
        || Path::new(relative)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return fail(
            "invalid_path",
            "expected a relative Markdown path inside the vault",
        );
    }
    let mut path = root.to_path_buf();
    for part in Path::new(relative).components() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_symlink() => {
                return fail(
                    "invalid_path",
                    "symbolic links are outside the note namespace",
                );
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(path)
}

fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or("missing parent")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && !meta.is_symlink()
    {
        tmp.as_file().set_permissions(meta.permissions())?;
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    crate::sync_dir(parent)?;
    Ok(())
}

// Both files are validated before recording the intent. A killed writer finishes on next open.
#[derive(Serialize, Deserialize)]
struct Change {
    path: String,
    before: Option<String>,
    content: String,
}
pub(crate) fn recover(root: &Path) -> Result<()> {
    let intent = root.join(".memka/pending.json");
    let data = match read_no_follow(&intent) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let changes: Vec<Change> = serde_json::from_str(&data)?;
    // Pass 1: validate every entry before writing anything so a conflict never leaves a half-applied pair.
    let mut pending = Vec::with_capacity(changes.len());
    for c in changes {
        let p = safe_path(root, &c.path)?;
        let current = optional_read(&p)?;
        if current.as_ref() == Some(&c.content) {
            continue;
        }
        if current.as_deref().map(checksum) != c.before {
            return fail(
                "conflict",
                "external change during supersession; pending transaction retained",
            );
        }
        pending.push((p, c.content));
    }
    // Pass 2: apply validated writes atomically, then remove and fsync the intent file removal.
    for (p, content) in pending {
        atomic(&p, content.as_bytes())?;
    }
    fs::remove_file(&intent)?;
    if let Some(parent) = intent.parent() {
        crate::sync_dir(parent)?;
    }
    Ok(())
}
fn optional_read(path: &Path) -> Result<Option<String>> {
    match read_no_follow(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn writable(current: Option<&str>, expected: Option<&str>) -> Result<()> {
    if let Some(raw) = current
        && frontmatter(raw)?
            .0
            .get("locked")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return fail("locked", "note is locked");
    }
    if let Some(want) = expected
        && current.map(checksum).as_deref() != Some(want)
    {
        return fail("checksum_conflict", "note checksum has changed");
    }
    Ok(())
}
fn render(meta: &Mapping, body: &str) -> Result<String> {
    let mut yaml = serde_saphyr::to_string(meta)?;
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }
    Ok(format!("---\n{yaml}---\n{body}"))
}
fn set<T: Serialize>(meta: &mut Mapping, k: &str, v: T) -> Result<()> {
    meta.insert(k.to_owned(), serde_json::to_value(v)?);
    Ok(())
}
fn validate(meta: &Mapping, strict_status: bool) -> Result<()> {
    if strict_status
        && let Some(s) = meta.get("status")
        && !s.is_null()
        && !matches!(s.as_str(), Some("current" | "superseded"))
    {
        return fail("invalid_status", "status must be current or superseded");
    }
    for k in ["locked", "bm_parse_semantics"] {
        if meta
            .get(k)
            .is_some_and(|v| !v.is_null() && v.as_bool().is_none())
        {
            return Err(format!("{k} must be boolean").into());
        }
    }
    Ok(())
}
fn summary(n: &Note) -> Value {
    json!({"path":n.path,"title":n.title,"permalink":n.permalink,"project":n.project,"type":n.note_type,"status":n.status})
}
fn strip_closing_hashes(s: &str) -> &str {
    let trimmed = s.trim_end();
    let without = trimmed.trim_end_matches('#');
    if without.len() < trimmed.len()
        && (without.is_empty() || without.ends_with(|c: char| c.is_ascii_whitespace()))
    {
        without.trim_end()
    } else {
        trimmed
    }
}
fn section(body: &str, name: &str) -> Result<Range<usize>> {
    let mut result = None;
    let mut pos = 0;
    let mut fence = Fence::default();
    for line in body.split_inclusive('\n') {
        if !fence.code(line) {
            let s = line.trim();
            let level = s.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&level) && s[level..].starts_with(char::is_whitespace) {
                if let Some((start, depth)) = result
                    && level <= depth
                {
                    return Ok(start..pos);
                }
                if result.is_none()
                    && strip_closing_hashes(s[level..].trim())
                        .eq_ignore_ascii_case(name.trim_start_matches('#').trim())
                {
                    result = Some((pos + line.len(), level));
                }
            }
        }
        pos += line.len();
    }
    result
        .map(|(start, _)| start..body.len())
        .ok_or_else(|| "section not found".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    identifier: String,
    section: Option<String>,
    start_line: Option<usize>,
    end_line: Option<usize>,
    max_tokens: Option<usize>,
    include_content: Option<bool>,
}
pub fn read(store: &mut Store, a: Read) -> Result<Value> {
    let _lock = store.lock_fresh()?;
    let c = &store.index().catalog;
    let n = &c.notes[c.resolve(&a.identifier)?];
    let raw = read_no_follow(&safe_path(store.root(), &n.path)?)?;
    let mut result = summary(n);
    let obj = result.as_object_mut().unwrap();
    obj.extend([
        ("checksum".into(), json!(checksum(&raw))),
        ("tags".into(), json!(n.tags)),
        ("locked".into(), json!(n.locked)),
        ("created".into(), json!(n.created)),
        ("modified".into(), json!(n.modified)),
        ("bm_parse_semantics".into(), json!(n.bm_parse_semantics)),
    ]);
    if a.include_content.unwrap_or(true) {
        let mut content = raw.as_str();
        if let Some(name) = a.section {
            let (_, body) = frontmatter(content)?;
            content = &body[section(body, &name)?];
        }
        let start = a.start_line.unwrap_or(1);
        let end = a.end_line.unwrap_or(usize::MAX);
        if start == 0 || end < start {
            return Err("invalid 1-based line range".into());
        }
        let mut byte_start = content.len();
        let mut byte_end = content.len();
        let mut pos = 0;
        let mut line_no = 0usize;
        for line in content.split_inclusive('\n') {
            line_no += 1;
            if line_no == start {
                byte_start = pos;
            }
            pos += line.len();
            if line_no == end {
                byte_end = pos;
                break;
            }
        }
        let selected = if byte_start < byte_end {
            &content[byte_start..byte_end]
        } else {
            ""
        };
        let max_bytes = a.max_tokens.unwrap_or(usize::MAX).saturating_mul(4);
        let prefix = crate::utf8_prefix(selected, max_bytes);
        obj.insert("content".into(), json!(prefix));
        obj.insert("truncated".into(), json!(prefix.len() < selected.len()));
    }
    Ok(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteNote {
    pub path: Option<String>,
    pub title: Option<String>,
    directory: Option<String>,
    content: String,
    tags: Option<Vec<String>>,
    project: Option<String>,
    status: Option<String>,
    supersedes: Option<String>,
    expected_checksum: Option<String>,
    #[serde(default)]
    allow_secrets: bool,
}

pub fn write(store: &mut Store, a: WriteNote) -> Result<Value> {
    let _lock = store.lock_fresh()?;
    let c = &store.index().catalog;
    let root = store.root();
    let mut path = match &a.path {
        Some(p) => p.clone(),
        None => {
            let title = a
                .title
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or("path or title required")?;
            let mut base = slug(title);
            if base.len() > 220 {
                let prefix_len = crate::utf8_prefix(&base, 200).len();
                base.truncate(prefix_len);
                base.push_str(&format!("-{}", &checksum(title)[..12]));
            }
            let file = format!("{base}.md");
            match a.directory.as_deref() {
                None | Some("") => file,
                Some(dir) => format!("{dir}/{file}"),
            }
        }
    };
    if a.path.is_none()
        && let Some(raw) = optional_read(&safe_path(root, &path)?)?
        && field(&frontmatter(&raw)?.0, "title") != a.title.as_deref().map(str::trim)
    {
        let base = path.strip_suffix(".md").unwrap();
        path = format!("{base}-{}.md", &checksum(a.title.as_deref().unwrap())[..12]);
    }
    let dest = safe_path(root, &path)?;
    let old = optional_read(&dest)?;
    writable(old.as_deref(), a.expected_checksum.as_deref())?;
    let mut meta = frontmatter(old.as_deref().unwrap_or(""))?.0;
    if a.path.is_none()
        && old.is_some()
        && field(&meta, "title") != a.title.as_deref().map(str::trim)
    {
        return fail(
            "path_collision",
            "generated path belongs to a different title",
        );
    }
    guard(&a.content, a.allow_secrets)?;
    let (fields, body) = frontmatter(&a.content)?;
    let strict_status = a.status.is_some() || fields.contains_key("status");
    meta.extend(fields);
    if let Some(t) = &a.title {
        set(&mut meta, "title", t)?;
    }
    if field(&meta, "title").is_none() {
        set(
            &mut meta,
            "title",
            Path::new(&path)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("note"),
        )?;
    }
    if !meta.contains_key("type") {
        set(&mut meta, "type", "note")?;
    }
    if !meta.contains_key("permalink") {
        let p = Path::new(&path).with_extension("");
        set(
            &mut meta,
            "permalink",
            p.components()
                .map(|c| slug(&c.as_os_str().to_string_lossy()))
                .collect::<Vec<_>>()
                .join("/"),
        )?;
    }
    if let Some(v) = a.tags {
        set(&mut meta, "tags", v)?;
    }
    if let Some(v) = a.project {
        set(&mut meta, "project", v)?;
    }
    if let Some(v) = a.status {
        set(&mut meta, "status", v)?;
    }
    validate(&meta, strict_status)?;
    let mut body = body.to_owned();
    let mut changes = vec![];
    if let Some(id) = a.supersedes {
        let target = &c.notes[c.resolve(&id)?];
        if target.path == path
            || (old.is_some()
                && dest.canonicalize()? == safe_path(root, &target.path)?.canonicalize()?)
        {
            return fail("invalid_target", "a note cannot supersede itself");
        }
        let target_path = safe_path(root, &target.path)?;
        let raw = read_no_follow(&target_path)?;
        writable(Some(&raw), None)?;
        let (mut fields, old_body) = frontmatter(&raw)?;
        let date = crate::format_utc_date(crate::now());
        let title = field(&meta, "title").unwrap_or("note");
        let marker = format!("by [[{title}]]");
        let already = old_body
            .lines()
            .any(|l| l.starts_with("- [status] superseded ") && l.ends_with(&marker));
        let mut target_body = old_body.to_owned();
        if !already {
            target_body.push_str(&format!("\n- [status] superseded {date} {marker}\n"));
        }
        set(&mut fields, "status", "superseded")?;
        let link = format!("- supersedes [[{}]]", target.permalink);
        if !body.lines().any(|l| l.trim() == link) {
            body.push_str(&format!("\n{link}\n"));
        }
        changes.push(Change {
            path: target.path.clone(),
            before: Some(checksum(&raw)),
            content: render(&fields, &target_body)?,
        });
    }
    let content = render(&meta, &body)?;
    guard(&content, a.allow_secrets)?;
    if changes.is_empty() {
        atomic(&dest, content.as_bytes())?;
    } else {
        for ch in &changes {
            guard(&ch.content, a.allow_secrets)?;
        }
        changes.insert(
            0,
            Change {
                path: path.clone(),
                before: old.as_deref().map(checksum),
                content: content.clone(),
            },
        );
        atomic(
            &root.join(".memka/pending.json"),
            &serde_json::to_vec(&changes)?,
        )?;
        recover(root)?;
    }
    store.invalidate();
    Ok(json!({"path":path,"checksum":checksum(&content)}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub identifier: String,
    pub command: String,
    pub expected_checksum: Option<String>,
    pub content: Option<String>,
    pub find: Option<String>,
    pub replacement: Option<String>,
    pub section: Option<String>,
    pub metadata: Option<Mapping>,
    #[serde(default)]
    pub allow_secrets: bool,
}
pub fn edit(store: &mut Store, a: Edit) -> Result<Value> {
    let _lock = store.lock_fresh()?;
    let c = &store.index().catalog;
    let n = &c.notes[c.resolve(&a.identifier)?];
    let path = safe_path(store.root(), &n.path)?;
    let raw = read_no_follow(&path)?;
    writable(Some(&raw), a.expected_checksum.as_deref())?;
    let (mut fields, body) = frontmatter(&raw)?;
    let header = &raw[..raw.len() - body.len()];
    let mut strict_status = false;
    let content = || a.content.as_deref().ok_or("content required");
    let updated = match a.command.as_str() {
        "append" => format!(
            "{raw}{}{text}",
            if raw.ends_with('\n') { "" } else { "\n" },
            text = content()?
        ),
        "prepend" => format!("{header}{}\n{body}", content()?),
        "find_replace" => {
            let find = a
                .find
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or("find required")?;
            if body.matches(find).count() != 1 {
                return fail("match_count", "find must match exactly once in the body");
            }
            format!(
                "{header}{}",
                body.replacen(
                    find,
                    a.replacement
                        .as_deref()
                        .or(a.content.as_deref())
                        .ok_or("replacement required")?,
                    1
                )
            )
        }
        "replace_section" => {
            let span = section(body, a.section.as_deref().ok_or("section required")?)?;
            let mut result = body.to_owned();
            let separator = if body[..span.start].ends_with('\n') {
                ""
            } else {
                "\n"
            };
            result.replace_range(
                span,
                &format!("{separator}{}\n", content()?.trim_end_matches('\n')),
            );
            format!("{header}{result}")
        }
        "set_metadata" => {
            let metadata = a.metadata.ok_or("metadata required")?;
            for (k, v) in metadata {
                if k == "status" {
                    strict_status = true;
                }
                if v.is_null() {
                    fields.remove(&k);
                } else {
                    fields.insert(k, v);
                }
            }
            validate(&fields, strict_status)?;
            render(&fields, body)?
        }
        "delete" => {
            fs::remove_file(&path)?;
            if let Some(parent) = path.parent() {
                crate::sync_dir(parent)?;
            }
            let res = json!({"path":n.path,"deleted":true});
            store.invalidate();
            return Ok(res);
        }
        _ => return Err("unknown edit command".into()),
    };
    let (meta, _) = frontmatter(&updated)?;
    validate(&meta, strict_status)?;
    guard(&updated, a.allow_secrets)?;
    atomic(&path, updated.as_bytes())?;
    let res = json!({"path":n.path,"checksum":checksum(&updated)});
    store.invalidate();
    Ok(res)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    identifier: Option<String>,
    command: Option<String>,
    depth: Option<usize>,
    limit: Option<usize>,
}
pub fn context(c: &Catalog, a: Context) -> Result<Value> {
    if a.identifier.is_some() && a.command.is_some() {
        return Err("choose identifier or command".into());
    }
    let limit = a.limit.unwrap_or(50);
    match a.command.as_deref() {
        Some("projects") => {
            let mut counts = BTreeMap::new();
            for n in &c.notes {
                *counts.entry(&n.project).or_insert(0) += 1;
            }
            Ok(json!(counts))
        }
        Some("recent") => {
            let mut notes: Vec<_> = c.notes.iter().collect();
            notes.sort_by_key(|n| std::cmp::Reverse(n.timestamp));
            Ok(json!(
                notes
                    .into_iter()
                    .take(limit)
                    .map(summary)
                    .collect::<Vec<_>>()
            ))
        }
        Some(_) => Err("unknown context command".into()),
        None => {
            let start = c.resolve(a.identifier.as_deref().ok_or("identifier required")?)?;
            let depth = a.depth.unwrap_or(1);
            if !(1..=3).contains(&depth) {
                return Err("depth must be 1–3".into());
            }
            if limit == 0 {
                return Ok(json!({
                    "notes": [],
                    "relations": [],
                    "observations": c.notes[start].observations,
                    "truncated": true
                }));
            }
            let mut seen = BTreeSet::from([start]);
            let mut queue = VecDeque::from([(start, 0)]);
            let mut notes = vec![];
            let mut truncated = false;
            while let Some((i, d)) = queue.pop_front() {
                let mut entry = summary(&c.notes[i]);
                entry["depth"] = json!(d);
                notes.push(entry);
                if d < depth {
                    for &j in &c.neighbors[i] {
                        if seen.contains(&j) {
                            continue;
                        }
                        if seen.len() >= limit {
                            truncated = true;
                            continue;
                        }
                        seen.insert(j);
                        queue.push_back((j, d + 1));
                    }
                }
            }
            let mut edges = vec![];
            for &i in &seen {
                for (j, kind) in &c.edges[i] {
                    if seen.contains(j) {
                        edges.push(
                            json!({"from":c.notes[i].path,"to":c.notes[*j].path,"type":kind}),
                        );
                    }
                }
            }
            Ok(
                json!({"notes":notes,"relations":edges,"observations":c.notes[start].observations,"truncated":truncated}),
            )
        }
    }
}
