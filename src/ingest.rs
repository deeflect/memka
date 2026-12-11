use crate::Result;
use chrono::{DateTime, NaiveDate};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub ts: i64,
    pub text: String,
    pub tags: Vec<String>,
    pub source: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Timestamp {
    Seconds(i64),
    Iso(String),
}
fn epoch(ts: Timestamp) -> Result<i64> {
    match ts {
        Timestamp::Seconds(s) => Ok(s),
        Timestamp::Iso(s) => {
            if let Ok(d) = DateTime::parse_from_rfc3339(&s) {
                return Ok(d.timestamp());
            }
            Ok(NaiveDate::parse_from_str(&s, "%Y-%m-%d")?
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp())
        }
    }
}

#[derive(Deserialize)]
struct Record {
    id: String,
    ts: Timestamp,
    text: String,
    #[serde(default)]
    tags: Vec<String>,
    source: Option<String>,
}

pub fn load(root: &Path, relative: &str, modified: i64) -> Result<Vec<Memory>> {
    Ok(load_note(root, relative, modified)?.0)
}

pub fn load_note(
    root: &Path,
    relative: &str,
    modified: i64,
) -> Result<(Vec<Memory>, Option<crate::notes::Note>)> {
    let bytes = std::fs::read(root.join(relative))?;
    let unknown = Path::new(relative).extension().is_none();
    if unknown && bytes.contains(&0) {
        return Ok((vec![], None));
    }
    let body = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) if unknown => return Ok((vec![], None)),
        Err(e) => return Err(format!("{relative}: {e}").into()),
    };
    let ext = relative
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut note = None;
    let mut out = Vec::new();
    if ext == "jsonl" || ext == "ndjson" {
        let mut ids = std::collections::HashSet::new();
        for (i, line) in body
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            let parse = || -> Result<Memory> {
                let row: Record = serde_json::from_str(line)?;
                if row.id.trim().is_empty() || row.text.trim().is_empty() {
                    return Err("empty id or text".into());
                }
                Ok(Memory {
                    id: row.id,
                    text: row.text,
                    ts: epoch(row.ts)?,
                    tags: row.tags,
                    source: row.source.unwrap_or_else(|| relative.to_owned()),
                })
            };
            let row = parse().map_err(|e| format!("{relative}:{}: {e}", i + 1))?;
            if !ids.insert(row.id.clone()) {
                return Err(format!("{relative}:{}: duplicate id {}", i + 1, row.id).into());
            }
            out.push(row);
        }
    } else {
        let markdown = matches!(ext.as_str(), "md" | "markdown");
        let mut content = body.as_str();
        if markdown {
            let (fields, body) =
                crate::notes::frontmatter(content).map_err(|e| format!("{relative}: {e}"))?;
            let parsed = crate::notes::Note::parse(relative, &fields, body, modified)?;
            if content.len() != body.len() {
                out.push(Memory {
                    id: relative.into(),
                    ts: parsed.timestamp,
                    text: format!("{}\n{}", parsed.title, body.trim())
                        .trim_end()
                        .to_owned(),
                    tags: parsed.tags.clone(),
                    source: relative.into(),
                });
                return Ok((out, Some(parsed)));
            }
            note = Some(parsed);
            content = body;
        }
        let mut buf = String::new();
        let mut start = 1;
        let mut fence: Option<(char, usize)> = None;
        let mut flush = |buf: &mut String, start| {
            let text = buf.trim();
            if !text.is_empty() {
                out.push(Memory {
                    id: format!("{relative}#L{start}"),
                    ts: modified,
                    text: text.into(),
                    tags: vec![],
                    source: relative.into(),
                });
            }
            buf.clear();
        };
        let mut lines = content.lines().enumerate().peekable();
        while let Some((i, line)) = lines.next() {
            let trimmed = line.trim_start();
            let setext = markdown
                && fence.is_none()
                && !trimmed.is_empty()
                && !trimmed.starts_with(['#', '-', '=', '`', '~'])
                && lines.peek().is_some_and(|(_, next)| {
                    let s = next.trim();
                    !s.is_empty() && (s.bytes().all(|c| c == b'=') || s.bytes().all(|c| c == b'-'))
                });
            let n = trimmed.bytes().take_while(|b| *b == b'#').count();
            let heading = markdown
                && fence.is_none()
                && (1..=6).contains(&n)
                && trimmed[n..].starts_with(char::is_whitespace);
            if heading || setext || (!markdown && trimmed.is_empty()) {
                flush(&mut buf, start);
            }
            if buf.is_empty() {
                if trimmed.is_empty() {
                    continue;
                }
                start = i + 1;
            }
            buf.push_str(line);
            buf.push('\n');
            if markdown {
                for c in ['`', '~'] {
                    let run = trimmed.chars().take_while(|x| *x == c).count();
                    if run >= 3 {
                        match fence {
                            None => fence = Some((c, run)),
                            Some((ch, len))
                                if ch == c && run >= len && trimmed[run..].trim().is_empty() =>
                            {
                                fence = None
                            }
                            _ => (),
                        }
                    }
                }
            }
        }
        flush(&mut buf, start);
    }
    Ok((out, note))
}

fn useful(word: &str) -> bool {
    !matches!(
        word,
        "a" | "an"
            | "the"
            | "of"
            | "for"
            | "in"
            | "on"
            | "to"
            | "and"
            | "or"
            | "is"
            | "at"
            | "by"
            | "as"
            | "was"
            | "were"
            | "with"
            | "from"
            | "what"
            | "why"
            | "which"
            | "who"
            | "how"
            | "does"
            | "did"
            | "we"
            | "it"
            | "our"
            | "that"
            | "this"
    )
}

pub fn tokens(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    for raw in text
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|s| !s.is_empty())
    {
        let mut parts = Vec::new();
        for seg in raw.split(['_', '-']).filter(|s| !s.is_empty()) {
            let mut last = 0;
            let mut prev = ' ';
            let mut iter = seg.char_indices().peekable();
            while let Some((i, c)) = iter.next() {
                if c.is_uppercase()
                    && (prev.is_lowercase()
                        || (prev.is_uppercase()
                            && iter.peek().is_some_and(|(_, n)| n.is_lowercase())))
                {
                    parts.push(&seg[last..i]);
                    last = i;
                }
                prev = c;
            }
            parts.push(&seg[last..]);
        }
        if parts.len() > 1 {
            result.push(raw.to_lowercase());
        }
        for part in parts {
            let s = part.to_lowercase();
            if useful(&s) {
                result.push(s);
            }
        }
    }
    result
}

pub fn entities(m: &Memory) -> Vec<String> {
    let mut out: Vec<_> = m
        .tags
        .iter()
        .map(|s| s.trim_start_matches('#').to_lowercase())
        .collect();
    for term in m.text.split('`').skip(1).step_by(2) {
        if !term.is_empty() && term.len() <= 100 && !term.contains('\n') {
            out.push(term.to_lowercase());
        }
    }
    for raw in m.text.split_whitespace() {
        let s = raw
            .trim_end_matches('.')
            .trim_matches(|c: char| ",;:!?()[]{}<>\"'`*".contains(c));
        if s.len() < 2 {
            continue;
        }
        if s.starts_with(['#', '@'])
            || s.contains(['-', '_', '/', '.'])
            || s.chars().next().is_some_and(char::is_uppercase)
            || s.chars().skip(1).any(char::is_uppercase)
        {
            out.push(s.trim_start_matches('#').to_lowercase());
            if let Some((_, url)) = s.split_once("://")
                && let Some(host) = url.split('/').next()
            {
                out.push(host.to_lowercase());
            }
            if let Some(date) = s.get(..10).filter(|d| {
                d.as_bytes()[4] == b'-' && NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok()
            }) {
                out.push(date.to_owned());
            }
        }
    }
    if let Some(date) = DateTime::from_timestamp(m.ts, 0) {
        out.push(date.format("%Y-%m-%d").to_string());
    }
    out.retain(|s| !s.is_empty());
    out.sort_unstable();
    out.dedup();
    out
}
