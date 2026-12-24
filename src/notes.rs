use crate::Result;
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub type Mapping = Map<String, Value>;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Component, Path},
};

pub fn checksum(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

pub fn slug(s: &str) -> String {
    let slug = s
        .split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        format!("note-{}", &checksum(s)[..12])
    } else {
        slug
    }
}

pub fn frontmatter(text: &str) -> Result<(Mapping, &str)> {
    let mut lines = text.split_inclusive('\n');
    if lines.next().is_some_and(|l| l.trim_end() == "---") {
        let start = text.find('\n').map_or(text.len(), |p| p + 1);
        let mut end = start;
        for line in lines {
            if matches!(line.trim_end(), "---" | "...") {
                let yaml = &text[start..end];
                let fields = if yaml.trim().is_empty() {
                    Mapping::new()
                } else {
                    serde_saphyr::from_str::<Option<Mapping>>(yaml)?.unwrap_or_default()
                };
                return Ok((fields, &text[end + line.len()..]));
            }
            end += line.len();
        }
    }
    Ok((Mapping::new(), text))
}

#[derive(Default)]
pub struct Fence(Option<(u8, usize)>);
impl Fence {
    pub fn is_open(&self) -> bool {
        self.0.is_some()
    }
    pub fn code(&mut self, line: &str) -> bool {
        let bytes = line.trim_start().as_bytes();
        if let Some(&c @ (b'`' | b'~')) = bytes.first() {
            let n = bytes.iter().take_while(|&&b| b == c).count();
            if n >= 3 {
                match self.0 {
                    None if c == b'~' || !bytes[n..].contains(&b'`') => {
                        self.0 = Some((c, n));
                        return true;
                    }
                    Some((ch, len))
                        if ch == c
                            && n >= len
                            && bytes[n..].iter().all(u8::is_ascii_whitespace) =>
                    {
                        self.0 = None;
                        return true;
                    }
                    Some(_) => return true,
                    None => {}
                }
            }
        }
        self.0.is_some()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Observation {
    pub category: String,
    pub text: String,
    pub tags: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Link {
    pub kind: String,
    pub target: String,
    pub relative: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Note {
    pub path: String,
    pub title: String,
    pub note_type: String,
    pub tags: Vec<String>,
    pub permalink: String,
    pub project: String,
    pub inferred: bool,
    pub status: String,
    pub archived: bool,
    pub locked: bool,
    pub bm_parse_semantics: bool,
    pub created: Option<String>,
    pub modified: Option<String>,
    pub timestamp: i64,
    pub observations: Vec<Observation>,
    pub links: Vec<Link>,
    pub docs: Range<usize>,
}

pub fn field<'a>(m: &'a Mapping, key: &str) -> Option<&'a str> {
    m.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
fn bool_field(m: &Mapping, key: &str, default: bool) -> Result<bool> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| format!("{key} must be boolean").into()),
    }
}
impl Note {
    pub fn parse(path: &str, meta: &Mapping, body: &str, modified: i64) -> Result<Self> {
        let p = Path::new(path);
        let heading = || {
            let mut fence = Fence::default();
            body.lines().find_map(|l| {
                if fence.code(l) {
                    return None;
                }
                l.strip_prefix("# ")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
        };
        let title = field(meta, "title")
            .or_else(heading)
            .or_else(|| p.file_stem()?.to_str().map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or(path)
            .trim();
        let tags = match meta.get("tags") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s.trim().to_owned()),
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                })
                .filter(|s| !s.is_empty())
                .collect(),
            Some(Value::String(s)) => s
                .split(',')
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect(),
            _ => vec![],
        };
        let parent = path.split_once('/').map(|(dir, _)| dir);
        let project = field(meta, "project");
        let status = field(meta, "status").unwrap_or("current");
        let semantics = bool_field(meta, "bm_parse_semantics", true)?;
        let mut note = Self {
            path: path.into(),
            title: title.into(),
            note_type: field(meta, "type").unwrap_or("note").into(),
            tags,
            permalink: field(meta, "permalink")
                .map(String::from)
                .unwrap_or_else(|| p.with_extension("").to_string_lossy().into_owned()),
            project: project.or(parent).unwrap_or("main").into(),
            inferred: project.is_none() && parent.is_some(),
            status: status.into(),
            archived: path.split('/').any(|s| s.eq_ignore_ascii_case("archive")),
            locked: bool_field(meta, "locked", false)?,
            bm_parse_semantics: semantics,
            created: field(meta, "created").map(String::from),
            modified: field(meta, "modified").map(String::from),
            timestamp: field(meta, "modified")
                .and_then(|s| crate::parse_timestamp(s).ok())
                .unwrap_or(modified),
            observations: vec![],
            links: vec![],
            docs: 0..0,
        };
        let mut fence = Fence::default();
        if semantics {
            for line in body.lines().filter(|line| !fence.code(line)) {
                note.semantics(line);
            }
        }
        Ok(note)
    }
    pub fn stale(&self) -> bool {
        self.archived || self.status.eq_ignore_ascii_case("superseded")
    }
    fn semantics(&mut self, line: &str) {
        let line = line.trim_start();
        let bullet = ["- ", "* ", "+ "]
            .into_iter()
            .find_map(|p| line.strip_prefix(p))
            .map(str::trim_start);
        let inline = bullet.unwrap_or(line);
        let label = inline.strip_prefix('[').and_then(|s| s.split_once(']'));
        let excluded = label.is_some_and(|(k, _)| {
            matches!(k, " " | "x" | "X" | "-" | "/" | ">" | "?")
                || (k.contains(':') && k.bytes().all(|b| b.is_ascii_digit() || b":.".contains(&b)))
        });
        if !excluded && !line.starts_with('>') {
            let categorized = label.filter(|(k, text)| {
                !k.trim().is_empty()
                    && !k.contains(['[', '(', ')'])
                    && text.starts_with(char::is_whitespace)
                    && !text.trim().is_empty()
            });
            let (category, text) = categorized.unwrap_or(("note", inline));
            let tags: Vec<_> = text
                .split_whitespace()
                .filter_map(|t| t.strip_prefix('#'))
                .flat_map(|t| t.split('#'))
                .filter(|t| t.chars().next().is_some_and(char::is_alphanumeric))
                .map(String::from)
                .collect();
            if categorized.is_some() || !tags.is_empty() {
                self.observations.push(Observation {
                    category: category.trim().to_lowercase(),
                    text: text.trim().into(),
                    tags,
                });
            }
        }
        let kind = bullet
            .and_then(|s| s.split_once(char::is_whitespace))
            .filter(|(k, s)| {
                k.chars().all(|c| c.is_alphanumeric() || "_-".contains(c))
                    && s.trim_start().starts_with("[[")
            })
            .map_or("links_to", |(k, _)| k);
        // Strictly O(L) scanner: forward search positions are monotonic across `line`.
        let mut pos = 0;
        let mut next_wiki: Option<Option<usize>> = None;
        let mut next_md: Option<Option<usize>> = None;
        let mut next_lb: Option<Option<usize>> = None;
        let mut next_rparen: Option<Option<usize>> = None;
        while let Some(rel) = line[pos..].find(['[', '`', '\\']) {
            pos += rel;
            let rest = &line[pos..];
            if rest.starts_with('\\') {
                pos += 1;
                pos += line[pos..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            if rest.starts_with('`') {
                let n = rest.bytes().take_while(|&b| b == b'`').count();
                let tail = &rest[n..];
                pos += n + tail.find(&rest[..n]).map_or(0, |j| j + n);
                continue;
            }
            if rest.starts_with("[[") {
                let close = match next_wiki {
                    Some(Some(idx)) if idx >= pos + 2 => Some(idx),
                    Some(None) => None,
                    _ => {
                        let found = line[pos + 2..].find("]]").map(|j| pos + 2 + j);
                        next_wiki = Some(found);
                        found
                    }
                };
                if let Some(end) = close {
                    let target = line[pos + 2..end]
                        .split(['|', '#'])
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !target.is_empty() {
                        self.links.push(Link {
                            kind: kind.into(),
                            target: target.into(),
                            relative: false,
                        });
                    }
                    pos = end + 2;
                    continue;
                }
            }
            let md = match next_md {
                Some(Some(idx)) if idx > pos => Some(idx),
                Some(None) => None,
                _ => {
                    let found = line[pos + 1..].find("](").map(|j| pos + 1 + j);
                    next_md = Some(found);
                    found
                }
            };
            if let Some(md_pos) = md {
                let lb = match next_lb {
                    Some(Some(idx)) if idx > pos => Some(idx),
                    Some(None) => None,
                    _ => {
                        let found = line[pos + 1..].find('[').map(|j| pos + 1 + j);
                        next_lb = Some(found);
                        found
                    }
                };
                if lb.is_none_or(|i| i >= md_pos) {
                    let dest_start = md_pos + 2;
                    let rparen = match next_rparen {
                        Some(Some(idx)) if idx >= dest_start => Some(idx),
                        Some(None) => None,
                        _ => {
                            let found = line[dest_start..].find(')').map(|j| dest_start + j);
                            next_rparen = Some(found);
                            found
                        }
                    };
                    if let Some(end) = rparen {
                        let raw_target = line[dest_start..end].trim();
                        let target = if let Some(inner) = raw_target.strip_prefix('<') {
                            inner.split_once('>').map_or(raw_target, |(p, _)| p)
                        } else {
                            raw_target.split_ascii_whitespace().next().unwrap_or("")
                        };
                        let target = target.split('#').next().unwrap_or("");
                        let decoded =
                            urlencoding::decode(target).unwrap_or_else(|_| target.into());
                        if markdown(&decoded) && !decoded.contains("://") {
                            self.links.push(Link {
                                kind: "links_to".into(),
                                target: decoded.into_owned(),
                                relative: true,
                            });
                        }
                        pos = end + 1;
                        continue;
                    }
                }
            }
            pos += 1;
        }
    }
}

pub fn markdown(s: &str) -> bool {
    Path::new(s)
        .extension()
        .and_then(|v| v.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

#[derive(Default, Serialize, Deserialize)]
pub struct Catalog {
    pub notes: Vec<Note>,
    aliases: BTreeMap<String, Vec<usize>>,
    paths: BTreeMap<String, usize>,
    pub edges: Vec<Vec<(usize, String)>>,
    pub neighbors: Vec<Vec<usize>>,
    pub(crate) project_keys: FxHashSet<String>,
}
fn relative_path(source: &str, dest: &str) -> Option<String> {
    let joined = Path::new(source).parent()?.join(dest);
    let mut parts = vec![];
    for c in joined.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str()?),
            Component::CurDir => (),
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => return None,
        }
    }
    Some(parts.join("/"))
}
impl Catalog {
    pub fn new(notes: Vec<Note>) -> Self {
        let mut c = Self {
            edges: vec![vec![]; notes.len()],
            neighbors: vec![vec![]; notes.len()],
            notes,
            ..Default::default()
        };
        for (i, n) in c.notes.iter().enumerate() {
            c.paths.insert(n.path.clone(), i);
            c.project_keys.insert(n.project.to_lowercase());
            for part in n.path.split('/') {
                c.project_keys
                    .insert(part.trim_end_matches(".md").to_lowercase());
            }
            let path = Path::new(&n.path);
            for alias in [
                &n.path,
                &n.permalink,
                &n.title,
                path.with_extension("").to_str().unwrap_or(""),
                path.file_stem().and_then(|s| s.to_str()).unwrap_or(""),
            ] {
                let ids = c.aliases.entry(alias.to_lowercase()).or_default();
                if ids.last() != Some(&i) {
                    ids.push(i);
                }
            }
        }
        for (i, n) in c.notes.iter().enumerate() {
            let mut edges = BTreeSet::new();
            for link in &n.links {
                let id = c.link_target(n, link);
                if let Some(id) = id {
                    edges.insert((id, link.kind.clone()));
                }
            }
            for (id, kind) in edges {
                c.edges[i].push((id, kind));
                c.neighbors[i].push(id);
                c.neighbors[id].push(i);
            }
        }
        for v in &mut c.neighbors {
            v.sort_unstable();
            v.dedup();
        }
        c
    }
    pub fn link_target(&self, n: &Note, link: &Link) -> Option<usize> {
        if link.relative {
            relative_path(&n.path, &link.target).and_then(|p| self.paths.get(&p).copied())
        } else {
            self.resolve_inner(&link.target, Some(&n.project), true).ok()
        }
    }
    pub fn resolve(&self, id: &str) -> Result<usize> {
        self.resolve_inner(id, None, true)
    }
    fn resolve_inner(&self, id: &str, local: Option<&str>, allow_uri: bool) -> Result<usize> {
        let uri = allow_uri
            .then(|| id.trim().strip_prefix("memory://"))
            .flatten();
        let decoded = if let Some(uri) = uri {
            urlencoding::decode(uri)?
        } else {
            id.trim().into()
        };
        let id = decoded.strip_prefix("./").unwrap_or(&decoded);
        if let Some(&i) = self.paths.get(id) {
            return Ok(i);
        }
        if let Some((path, line)) = id.rsplit_once("#L")
            && line.parse::<usize>().is_ok()
            && let Some(&i) = self.paths.get(path)
        {
            return Ok(i);
        }
        let (scope, key) = id
            .split_once("::")
            .map_or((None, id), |(s, k)| (Some(s), k));
        let mut ids = self
            .aliases
            .get(&key.to_lowercase())
            .cloned()
            .unwrap_or_default();
        if ids.is_empty()
            && uri.is_some()
            && let Some((project, key)) = id.split_once('/')
        {
            return if project == "main" {
                self.resolve_inner(key, None, false)
            } else {
                self.resolve_inner(&format!("{project}::{key}"), None, false)
            };
        }
        let in_scope = |i: usize, s: &str| {
            self.notes[i].project.eq_ignore_ascii_case(s)
                || self.notes[i]
                    .permalink
                    .split_once('/')
                    .is_some_and(|(p, _)| p.eq_ignore_ascii_case(s))
        };
        if let Some(s) = scope {
            ids.retain(|&i| in_scope(i, s));
        } else if ids.len() > 1
            && let Some(s) = local
            && ids.iter().any(|&i| in_scope(i, s))
        {
            ids.retain(|&i| in_scope(i, s));
        }
        match ids.as_slice() {
            [i] => Ok(*i),
            [] => Err(format!("note not found: {id}").into()),
            _ => Err(format!("ambiguous identifier: {id}").into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn resolve_does_not_stack_overflow_on_repeated_memory_main_uri() {
        let catalog = Catalog::new(vec![]);
        let deep = format!("{}x", "memory://main/".repeat(20_000));
        assert!(catalog.resolve(&deep).is_err());
    }

    #[test]
    fn link_parser_is_linear_on_pathological_brackets() {
        let meta = Mapping::new();
        let start = Instant::now();
        let wiki_spam = "[[".repeat(50_000);
        let note = Note::parse("a.md", &meta, &wiki_spam, 0).unwrap();
        assert!(note.links.is_empty());
        let md_spam = format!("{}](", "[a".repeat(50_000));
        let note = Note::parse("b.md", &meta, &md_spam, 0).unwrap();
        assert!(note.links.is_empty());
        assert!(start.elapsed().as_millis() < 500);
    }
}
