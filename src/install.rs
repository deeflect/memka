use memka::Result;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    io::Write as _,
    path::{Path, PathBuf},
};

pub const DEFAULT_URL: &str = "http://127.0.0.1:8001/mcp";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Harness {
    Claude,
    Codex,
    Cursor,
    Agy,
    OpenCode,
}

impl Harness {
    pub const ALL: [Self; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Cursor,
        Self::Agy,
        Self::OpenCode,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Agy => "agy",
            Self::OpenCode => "opencode",
        }
    }

    pub fn rel_path(self) -> &'static str {
        match self {
            Self::Claude => ".claude.json",
            Self::Codex => ".codex/config.toml",
            Self::Cursor => ".cursor/mcp.json",
            Self::Agy => ".gemini/config/mcp_config.json",
            Self::OpenCode => ".config/opencode/opencode.json",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "cursor" => Ok(Self::Cursor),
            "agy" | "antigravity" => Ok(Self::Agy),
            "opencode" => Ok(Self::OpenCode),
            other => Err(format!(
                "unknown harness '{other}' (expected claude,codex,cursor,agy,opencode)"
            )
            .into()),
        }
    }
}

pub fn parse_only_list(items: &[String]) -> Result<Vec<Harness>> {
    if items.is_empty() {
        return Ok(Harness::ALL.to_vec());
    }
    let mut selected = HashSet::new();
    for item in items {
        if item.trim().is_empty() {
            return Err("--only expects a comma-separated list of harnesses".into());
        }
        for part in item.split(',') {
            if part.trim().is_empty() {
                return Err("empty harness name in --only".into());
            }
            selected.insert(Harness::parse(part)?);
        }
    }
    Ok(Harness::ALL
        .into_iter()
        .filter(|h| selected.contains(h))
        .collect())
}

fn validate_url(url: &str) -> Result<()> {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return Err("--url must start with http:// or https://".into());
    };
    if rest.is_empty() || url.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("--url must be a valid HTTP(S) URL without whitespace or control chars".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    SkippedMissing,
    Unchanged,
    WouldChange,
    Changed,
}

pub fn run_cli(
    action: Action,
    url: &str,
    only: &[String],
    apply: bool,
    out: &mut impl io::Write,
) -> Result<()> {
    if action == Action::Install {
        validate_url(url)?;
    }
    let harnesses = parse_only_list(only)?;
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or("HOME environment variable is not set")?;
    let results = run_in(&home, action, url, &harnesses, apply)?;
    let mut any_would_change = false;
    for (h, outcome) in results {
        let path = home.join(h.rel_path());
        let verb = match (action, outcome) {
            (_, Outcome::SkippedMissing) => {
                writeln!(out, "skip {:<8} {} (not found)", h.name(), path.display())?;
                continue;
            }
            (_, Outcome::Unchanged) => "unchanged",
            (Action::Install, Outcome::WouldChange) => {
                any_would_change = true;
                "would configure"
            }
            (Action::Uninstall, Outcome::WouldChange) => {
                any_would_change = true;
                "would remove"
            }
            (Action::Install, Outcome::Changed) => "configured",
            (Action::Uninstall, Outcome::Changed) => "removed",
        };
        writeln!(out, "{verb:<15} {:<8} {}", h.name(), path.display())?;
    }
    if !apply && any_would_change {
        writeln!(out, "(dry run; pass --apply to write changes)")?;
    }
    Ok(())
}

pub fn run_in(
    home: &Path,
    action: Action,
    url: &str,
    harnesses: &[Harness],
    apply: bool,
) -> Result<Vec<(Harness, Outcome)>> {
    if action == Action::Install {
        validate_url(url)?;
    }
    let mut outcomes = Vec::with_capacity(harnesses.len());
    for &h in harnesses {
        let path = home.join(h.rel_path());
        let outcome = process_file(h, &path, action, url, apply)?;
        outcomes.push((h, outcome));
    }
    Ok(outcomes)
}

fn backup_path(path: &Path) -> Result<PathBuf> {
    let mut name = path
        .file_name()
        .ok_or("invalid config path")?
        .to_os_string();
    name.push(".memka.bak");
    Ok(path.with_file_name(name))
}

fn sync_parent(parent: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

fn atomic_write_with_perms(path: &Path, bytes: &[u8], perms: fs::Permissions) -> Result<()> {
    let parent = path.parent().ok_or("missing parent directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.as_file().set_permissions(perms)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    sync_parent(parent)?;
    Ok(())
}

fn process_file(
    harness: Harness,
    path: &Path,
    action: Action,
    url: &str,
    apply: bool,
) -> Result<Outcome> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Outcome::SkippedMissing),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_file() {
        return Err(format!("refusing non-regular file {}", path.display()).into());
    }
    let raw =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let desired = (action == Action::Install).then_some(url);
    let updated = match harness {
        Harness::Claude => edit_mcp_servers_json(&raw, desired, true),
        Harness::Cursor | Harness::Agy => edit_mcp_servers_json(&raw, desired, false),
        Harness::OpenCode => edit_opencode_json(&raw, desired),
        Harness::Codex => edit_codex_toml(&raw, desired),
    }
    .map_err(|e| format!("{}: {e}", path.display()))?;

    let Some(updated) = updated else {
        return Ok(Outcome::Unchanged);
    };
    if !apply {
        return Ok(Outcome::WouldChange);
    }

    let bak = backup_path(path)?;
    match fs::symlink_metadata(&bak) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            atomic_write_with_perms(&bak, raw.as_bytes(), meta.permissions())?;
        }
        Ok(m) if m.is_file() => (),
        Ok(_) => return Err(format!("refusing non-regular backup file {}", bak.display()).into()),
        Err(e) => return Err(e.into()),
    }
    atomic_write_with_perms(path, updated.as_bytes(), meta.permissions())?;
    Ok(Outcome::Changed)
}

// --- Position-safe JSON surgical editor ---

struct JsonMember {
    key: String,
    key_start: usize,
    val_start: usize,
    val_end: usize,
}

fn skip_json_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn scan_json_string(b: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

fn scan_json_value(b: &[u8], start: usize) -> usize {
    match b[start] {
        b'"' => scan_json_string(b, start),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut i = start;
            while i < b.len() {
                match b[i] {
                    b'"' => i = scan_json_string(b, i),
                    b'{' | b'[' => {
                        depth += 1;
                        i += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        i += 1;
                        if depth == 0 {
                            return i;
                        }
                    }
                    _ => i += 1,
                }
            }
            i
        }
        _ => {
            let mut i = start;
            while i < b.len() && !matches!(b[i], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']')
            {
                i += 1;
            }
            i
        }
    }
}

fn parse_json_object(raw: &str, obj_start: usize, obj_end: usize) -> Result<Vec<JsonMember>> {
    let b = raw.as_bytes();
    if b.get(obj_start) != Some(&b'{') || obj_end <= obj_start || b.get(obj_end - 1) != Some(&b'}')
    {
        return Err("expected JSON object".into());
    }
    let mut members = Vec::new();
    let mut i = skip_json_ws(b, obj_start + 1);
    while i < obj_end - 1 {
        if b[i] == b'}' {
            break;
        }
        let key_start = i;
        let key_end = scan_json_string(b, key_start);
        let key: String = serde_json::from_str(&raw[key_start..key_end])?;
        i = skip_json_ws(b, key_end);
        let val_start = skip_json_ws(b, i + 1);
        let val_end = scan_json_value(b, val_start);
        members.push(JsonMember {
            key,
            key_start,
            val_start,
            val_end,
        });
        i = skip_json_ws(b, val_end);
        if b.get(i) == Some(&b',') {
            i = skip_json_ws(b, i + 1);
        }
    }
    Ok(members)
}

fn validate_root_json(raw: &str) -> Result<(usize, usize)> {
    let root: Value = serde_json::from_str(raw).map_err(|e| format!("malformed JSON ({e})"))?;
    if !root.is_object() {
        return Err("malformed JSON config: root must be an object".into());
    }
    let b = raw.as_bytes();
    let start = skip_json_ws(b, 0);
    let end = scan_json_value(b, start);
    Ok((start, end))
}

fn line_leading_ws(raw: &str, pos: usize) -> &str {
    let line_start = raw[..pos].rfind('\n').map_or(0, |i| i + 1);
    let ws_len = raw[line_start..]
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    &raw[line_start..line_start + ws_len]
}

fn detect_json_indent(raw: &str) -> &str {
    for line in raw.lines().skip(1) {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let ws = &line[..line.len() - trimmed.len()];
        if !ws.is_empty() && !trimmed.is_empty() {
            return ws;
        }
    }
    "  "
}

fn format_flat_server_obj(
    fields: &[(&str, &str)],
    base_indent: &str,
    unit: &str,
) -> Result<String> {
    let inner = format!("{base_indent}{unit}");
    let mut out = String::from("{\n");
    for (idx, (k, v)) in fields.iter().enumerate() {
        if idx > 0 {
            out.push_str(",\n");
        }
        out.push_str(&format!(
            "{inner}{}: {}",
            serde_json::to_string(k)?,
            serde_json::to_string(v)?
        ));
    }
    out.push('\n');
    out.push_str(base_indent);
    out.push('}');
    Ok(out)
}

fn find_unique_member<'a>(
    members: &'a [JsonMember],
    key: &str,
) -> Result<Option<(usize, &'a JsonMember)>> {
    let mut found = None;
    for (idx, m) in members.iter().enumerate() {
        if m.key == key {
            if found.is_some() {
                return Err(format!("duplicate key '{key}' in JSON object").into());
            }
            found = Some((idx, m));
        }
    }
    Ok(found)
}

fn upsert_member_in_object(
    raw: &str,
    obj_start: usize,
    obj_end: usize,
    key: &str,
    desired_val: &Value,
    render_val: impl FnOnce(&str, &str) -> Result<String>,
) -> Result<Option<String>> {
    let unit = detect_json_indent(raw);
    let members = parse_json_object(raw, obj_start, obj_end)?;
    if let Some((_, m)) = find_unique_member(&members, key)? {
        let current: Value = serde_json::from_str(&raw[m.val_start..m.val_end])?;
        if &current == desired_val {
            return Ok(None);
        }
        let base = line_leading_ws(raw, m.key_start);
        let rendered = render_val(base, unit)?;
        let out = format!("{}{}{}", &raw[..m.val_start], rendered, &raw[m.val_end..]);
        validate_root_json(&out)?;
        return Ok(Some(out));
    }
    let key_json = serde_json::to_string(key)?;
    let out = if let Some(last) = members.last() {
        let child_indent = if raw[obj_start + 1..last.key_start].contains('\n') {
            line_leading_ws(raw, last.key_start).to_owned()
        } else {
            format!("{}{unit}", line_leading_ws(raw, obj_start))
        };
        let rendered = render_val(&child_indent, unit)?;
        format!(
            "{},\n{child_indent}{key_json}: {rendered}{}",
            &raw[..last.val_end],
            &raw[last.val_end..]
        )
    } else {
        let obj_indent = line_leading_ws(raw, obj_start);
        let child_indent = format!("{obj_indent}{unit}");
        let rendered = render_val(&child_indent, unit)?;
        format!(
            "{}\n{child_indent}{key_json}: {rendered}\n{obj_indent}{}",
            &raw[..obj_start + 1],
            &raw[obj_end - 1..]
        )
    };
    validate_root_json(&out)?;
    Ok(Some(out))
}

fn remove_member_from_object(
    raw: &str,
    obj_start: usize,
    obj_end: usize,
    key: &str,
) -> Result<Option<String>> {
    let members = parse_json_object(raw, obj_start, obj_end)?;
    let Some((idx, m)) = find_unique_member(&members, key)? else {
        return Ok(None);
    };
    let out = if members.len() == 1 {
        format!("{}{}", &raw[..obj_start + 1], &raw[obj_end - 1..])
    } else if idx + 1 < members.len() {
        format!(
            "{}{}",
            &raw[..m.key_start],
            &raw[members[idx + 1].key_start..]
        )
    } else {
        format!("{}{}", &raw[..members[idx - 1].val_end], &raw[m.val_end..])
    };
    validate_root_json(&out)?;
    Ok(Some(out))
}

fn edit_mcp_servers_json(
    raw: &str,
    url: Option<&str>,
    include_http_type: bool,
) -> Result<Option<String>> {
    let (root_start, root_end) = validate_root_json(raw)?;
    let root_members = parse_json_object(raw, root_start, root_end)?;
    let servers_member = find_unique_member(&root_members, "mcpServers")?;

    let Some(url) = url else {
        let Some((_, sm)) = servers_member else {
            return Ok(None);
        };
        if raw.as_bytes().get(sm.val_start) != Some(&b'{') {
            return Err("malformed JSON config: 'mcpServers' must be an object".into());
        }
        return remove_member_from_object(raw, sm.val_start, sm.val_end, "memka");
    };

    let fields: Vec<(&str, &str)> = if include_http_type {
        vec![("type", "http"), ("url", url)]
    } else {
        vec![("url", url)]
    };
    let desired_entry = if include_http_type {
        json!({"type": "http", "url": url})
    } else {
        json!({"url": url})
    };

    if let Some((_, sm)) = servers_member {
        if raw.as_bytes().get(sm.val_start) != Some(&b'{') {
            return Err("malformed JSON config: 'mcpServers' must be an object".into());
        }
        upsert_member_in_object(
            raw,
            sm.val_start,
            sm.val_end,
            "memka",
            &desired_entry,
            |base, unit| format_flat_server_obj(&fields, base, unit),
        )
    } else {
        let desired_outer = json!({"memka": desired_entry});
        upsert_member_in_object(
            raw,
            root_start,
            root_end,
            "mcpServers",
            &desired_outer,
            |base, unit| {
                let inner = format!("{base}{unit}");
                let entry = format_flat_server_obj(&fields, &inner, unit)?;
                Ok(format!("{{\n{inner}\"memka\": {entry}\n{base}}}"))
            },
        )
    }
}

fn edit_opencode_json(raw: &str, url: Option<&str>) -> Result<Option<String>> {
    let (root_start, root_end) = validate_root_json(raw)?;
    let root_members = parse_json_object(raw, root_start, root_end)?;
    let mcp_member = find_unique_member(&root_members, "mcp")?;

    let Some(url) = url else {
        let Some((_, mm)) = mcp_member else {
            return Ok(None);
        };
        if raw.as_bytes().get(mm.val_start) != Some(&b'{') {
            return Err("malformed OpenCode config: 'mcp' must be an object".into());
        }
        let mcp_members = parse_json_object(raw, mm.val_start, mm.val_end)?;
        let mut current_doc = raw.to_owned();
        let mut changed = false;
        if let Some((_, sm)) = find_unique_member(&mcp_members, "servers")? {
            if current_doc.as_bytes().get(sm.val_start) != Some(&b'{') {
                return Err("malformed OpenCode config: 'mcp.servers' must be an object".into());
            }
            if let Some(next) =
                remove_member_from_object(&current_doc, sm.val_start, sm.val_end, "memka")?
            {
                current_doc = next;
                changed = true;
            }
        }
        // Re-scan in case legacy v1 `mcp.memka` is also present.
        let (rs, re) = validate_root_json(&current_doc)?;
        let rm = parse_json_object(&current_doc, rs, re)?;
        if let Some((_, mm2)) = find_unique_member(&rm, "mcp")?
            && let Some(next) =
                remove_member_from_object(&current_doc, mm2.val_start, mm2.val_end, "memka")?
        {
            current_doc = next;
            changed = true;
        }
        return Ok(changed.then_some(current_doc));
    };

    let fields = [("type", "remote"), ("url", url)];
    let desired_entry = json!({"type": "remote", "url": url});

    if let Some((_, mm)) = mcp_member {
        if raw.as_bytes().get(mm.val_start) != Some(&b'{') {
            return Err("malformed OpenCode config: 'mcp' must be an object".into());
        }
        let mcp_members = parse_json_object(raw, mm.val_start, mm.val_end)?;
        if let Some((_, sm)) = find_unique_member(&mcp_members, "servers")? {
            if raw.as_bytes().get(sm.val_start) != Some(&b'{') {
                return Err("malformed OpenCode config: 'mcp.servers' must be an object".into());
            }
            return upsert_member_in_object(
                raw,
                sm.val_start,
                sm.val_end,
                "memka",
                &desired_entry,
                |base, unit| format_flat_server_obj(&fields, base, unit),
            );
        }
        // Legacy OpenCode v1 stores servers directly under `mcp` when keys other than `timeout` exist.
        let is_legacy_v1 = mcp_members.iter().any(|m| m.key != "timeout");
        if is_legacy_v1 {
            return upsert_member_in_object(
                raw,
                mm.val_start,
                mm.val_end,
                "memka",
                &desired_entry,
                |base, unit| format_flat_server_obj(&fields, base, unit),
            );
        }
        let desired_servers = json!({"memka": desired_entry});
        upsert_member_in_object(
            raw,
            mm.val_start,
            mm.val_end,
            "servers",
            &desired_servers,
            |base, unit| {
                let inner = format!("{base}{unit}");
                let entry = format_flat_server_obj(&fields, &inner, unit)?;
                Ok(format!("{{\n{inner}\"memka\": {entry}\n{base}}}"))
            },
        )
    } else {
        let desired_mcp = json!({"servers": {"memka": desired_entry}});
        upsert_member_in_object(
            raw,
            root_start,
            root_end,
            "mcp",
            &desired_mcp,
            |base, unit| {
                let s_indent = format!("{base}{unit}");
                let m_indent = format!("{s_indent}{unit}");
                let entry = format_flat_server_obj(&fields, &m_indent, unit)?;
                Ok(format!(
                    "{{\n{s_indent}\"servers\": {{\n{m_indent}\"memka\": {entry}\n{s_indent}}}\n{base}}}"
                ))
            },
        )
    }
}

// --- Position-safe TOML validator & surgical editor for Codex ---

struct TomlStmt {
    key_path: Vec<String>,
    val_raw: String,
    line_start: usize,
    stmt_end: usize,
}

struct TomlSection {
    is_array: bool,
    path: Vec<String>,
    header_start: usize,
    last_stmt_end: usize,
    stmts: Vec<TomlStmt>,
}

struct TomlDoc {
    root_stmts: Vec<TomlStmt>,
    sections: Vec<TomlSection>,
}

fn skip_toml_hspace(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t') {
        i += 1;
    }
    i
}

fn skip_toml_comment_eol(b: &[u8], mut i: usize) -> Result<usize> {
    i = skip_toml_hspace(b, i);
    if i < b.len() && b[i] == b'#' {
        i += 1;
        while i < b.len() && b[i] != b'\n' {
            if b[i] == b'\r' && b.get(i + 1) != Some(&b'\n') {
                return Err("malformed TOML: bare CR in comment".into());
            }
            i += 1;
        }
    }
    if i == b.len() {
        return Ok(i);
    }
    if b[i] == b'\r' {
        if b.get(i + 1) != Some(&b'\n') {
            return Err("malformed TOML: bare CR".into());
        }
        return Ok(i + 2);
    }
    if b[i] == b'\n' {
        return Ok(i + 1);
    }
    Err("malformed TOML: unexpected trailing tokens on line".into())
}

fn skip_toml_ws_and_comments(b: &[u8], mut i: usize) -> Result<usize> {
    loop {
        i = skip_toml_hspace(b, i);
        if i < b.len() && b[i] == b'#' {
            i = skip_toml_comment_eol(b, i)?;
        } else if i < b.len() && b[i] == b'\n' {
            i += 1;
        } else if i < b.len() && b[i] == b'\r' {
            if b.get(i + 1) != Some(&b'\n') {
                return Err("malformed TOML: bare CR".into());
            }
            i += 2;
        } else {
            return Ok(i);
        }
    }
}

fn scan_toml_basic_string(raw: &str, start: usize, multiline: bool) -> Result<(usize, String)> {
    let b = raw.as_bytes();
    let mut i = start + if multiline { 3 } else { 1 };
    let mut decoded = String::new();
    while i < b.len() {
        if multiline && b[i..].starts_with(b"\"\"\"") {
            let mut quotes = 3;
            while quotes < 5 && b.get(i + quotes) == Some(&b'"') {
                decoded.push('"');
                quotes += 1;
            }
            return Ok((i + quotes, decoded));
        }
        if !multiline && b[i] == b'"' {
            return Ok((i + 1, decoded));
        }
        match b[i] {
            b'\n' | b'\r' if !multiline => {
                return Err("malformed TOML: unterminated basic string".into());
            }
            b'\\' => {
                i += 1;
                if i >= b.len() {
                    return Err("malformed TOML: trailing backslash in string".into());
                }
                match b[i] {
                    b'"' => {
                        decoded.push('"');
                        i += 1;
                    }
                    b'\\' => {
                        decoded.push('\\');
                        i += 1;
                    }
                    b'b' => {
                        decoded.push('\u{0008}');
                        i += 1;
                    }
                    b'f' => {
                        decoded.push('\u{000c}');
                        i += 1;
                    }
                    b'n' => {
                        decoded.push('\n');
                        i += 1;
                    }
                    b'r' => {
                        decoded.push('\r');
                        i += 1;
                    }
                    b't' => {
                        decoded.push('\t');
                        i += 1;
                    }
                    b'e' => {
                        decoded.push('\u{001b}');
                        i += 1;
                    }
                    b'u' | b'U' => {
                        let width = if b[i] == b'u' { 4 } else { 8 };
                        i += 1;
                        let hex = raw
                            .get(i..i + width)
                            .ok_or("malformed TOML: truncated unicode escape")?;
                        if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                            return Err("malformed TOML: invalid unicode escape".into());
                        }
                        let code = u32::from_str_radix(hex, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .ok_or("malformed TOML: invalid unicode scalar")?;
                        decoded.push(code);
                        i += width;
                    }
                    b' ' | b'\t' | b'\r' | b'\n' if multiline => {
                        let mut saw_nl = false;
                        while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
                            if b[i] == b'\n' {
                                saw_nl = true;
                            }
                            i += 1;
                        }
                        if !saw_nl {
                            return Err("malformed TOML: invalid escape sequence".into());
                        }
                    }
                    _ => return Err("malformed TOML: invalid string escape".into()),
                }
            }
            _ => {
                let ch = raw[i..].chars().next().ok_or("invalid UTF-8")?;
                decoded.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Err("malformed TOML: unterminated string".into())
}

fn scan_toml_literal_string(raw: &str, start: usize, multiline: bool) -> Result<(usize, String)> {
    let b = raw.as_bytes();
    let mut i = start + if multiline { 3 } else { 1 };
    let content_start = i;
    while i < b.len() {
        if multiline && b[i..].starts_with(b"'''") {
            let mut quotes = 3;
            while quotes < 5 && b.get(i + quotes) == Some(&b'\'') {
                quotes += 1;
            }
            let content_end = i + (quotes - 3);
            return Ok((i + quotes, raw[content_start..content_end].to_owned()));
        }
        if !multiline && b[i] == b'\'' {
            return Ok((i + 1, raw[content_start..i].to_owned()));
        }
        if !multiline && matches!(b[i], b'\n' | b'\r') {
            return Err("malformed TOML: unterminated literal string".into());
        }
        i += 1;
    }
    Err("malformed TOML: unterminated literal string".into())
}

fn parse_toml_key_path(raw: &str, mut i: usize) -> Result<(usize, Vec<String>)> {
    let b = raw.as_bytes();
    let mut parts = Vec::new();
    loop {
        i = skip_toml_hspace(b, i);
        if i >= b.len() {
            return Err("malformed TOML: expected key".into());
        }
        let seg = match b[i] {
            b'"' => {
                if b[i..].starts_with(b"\"\"\"") {
                    return Err("malformed TOML: multiline string not allowed as key".into());
                }
                let (next, s) = scan_toml_basic_string(raw, i, false)?;
                i = next;
                s
            }
            b'\'' => {
                if b[i..].starts_with(b"'''") {
                    return Err("malformed TOML: multiline string not allowed as key".into());
                }
                let (next, s) = scan_toml_literal_string(raw, i, false)?;
                i = next;
                s
            }
            _ => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'-')) {
                    i += 1;
                }
                if i == start {
                    return Err("malformed TOML: invalid key".into());
                }
                raw[start..i].to_owned()
            }
        };
        parts.push(seg);
        i = skip_toml_hspace(b, i);
        if i < b.len() && b[i] == b'.' {
            i += 1;
            continue;
        }
        break;
    }
    Ok((i, parts))
}

fn valid_toml_scalar(tok: &str) -> bool {
    if tok.is_empty() {
        return false;
    }
    if matches!(
        tok,
        "true" | "false" | "inf" | "+inf" | "-inf" | "nan" | "+nan" | "-nan"
    ) {
        return true;
    }
    if let Some(hex) = tok.strip_prefix("0x") {
        return !hex.is_empty()
            && !hex.starts_with('_')
            && !hex.ends_with('_')
            && !hex.contains("__")
            && hex.bytes().all(|c| c.is_ascii_hexdigit() || c == b'_');
    }
    if let Some(oct) = tok.strip_prefix("0o") {
        return !oct.is_empty()
            && !oct.starts_with('_')
            && !oct.ends_with('_')
            && !oct.contains("__")
            && oct.bytes().all(|c| matches!(c, b'0'..=b'7' | b'_'));
    }
    if let Some(bin) = tok.strip_prefix("0b") {
        return !bin.is_empty()
            && !bin.starts_with('_')
            && !bin.ends_with('_')
            && !bin.contains("__")
            && bin.bytes().all(|c| matches!(c, b'0' | b'1' | b'_'));
    }
    // ISO date / time / datetime tokens
    if (tok.contains('-') || tok.contains(':'))
        && tok.bytes().any(|c| c.is_ascii_digit())
        && tok.bytes().all(|c| {
            c.is_ascii_digit()
                || matches!(
                    c,
                    b'-' | b':' | b'.' | b'T' | b't' | b' ' | b'Z' | b'z' | b'+'
                )
        })
        && !tok.starts_with([':', '.'])
    {
        let unsigned = tok.strip_prefix(['+', '-']).unwrap_or(tok);
        if unsigned.contains(':')
            || (unsigned.len() >= 10
                && unsigned.as_bytes().get(4) == Some(&b'-')
                && unsigned.as_bytes().get(7) == Some(&b'-'))
        {
            return true;
        }
    }
    // Decimal int or float
    let num = tok.strip_prefix(['+', '-']).unwrap_or(tok);
    if num.is_empty()
        || num.starts_with(['_', '.'])
        || num.ends_with(['_', '.'])
        || num.contains("__")
    {
        return false;
    }
    let cleaned = num.replace('_', "");
    cleaned.parse::<i64>().is_ok() || cleaned.parse::<f64>().is_ok_and(f64::is_finite)
}

fn scan_toml_value(raw: &str, i: usize) -> Result<usize> {
    let b = raw.as_bytes();
    if i >= b.len() {
        return Err("malformed TOML: missing value".into());
    }
    match b[i] {
        b'"' => {
            let ml = b[i..].starts_with(b"\"\"\"");
            Ok(scan_toml_basic_string(raw, i, ml)?.0)
        }
        b'\'' => {
            let ml = b[i..].starts_with(b"'''");
            Ok(scan_toml_literal_string(raw, i, ml)?.0)
        }
        b'[' => {
            let mut p = skip_toml_ws_and_comments(b, i + 1)?;
            while p < b.len() && b[p] != b']' {
                p = scan_toml_value(raw, p)?;
                p = skip_toml_ws_and_comments(b, p)?;
                if p < b.len() && b[p] == b',' {
                    p = skip_toml_ws_and_comments(b, p + 1)?;
                } else if p < b.len() && b[p] == b']' {
                    break;
                } else {
                    return Err("malformed TOML: expected ',' or ']' in array".into());
                }
            }
            if p >= b.len() || b[p] != b']' {
                return Err("malformed TOML: unclosed array".into());
            }
            Ok(p + 1)
        }
        b'{' => {
            let mut p = skip_toml_ws_and_comments(b, i + 1)?;
            let mut seen = HashSet::new();
            while p < b.len() && b[p] != b'}' {
                let (after_key, key_path) = parse_toml_key_path(raw, p)?;
                if !seen.insert(key_path) {
                    return Err("malformed TOML: duplicate key in inline table".into());
                }
                p = skip_toml_hspace(b, after_key);
                if b.get(p) != Some(&b'=') {
                    return Err("malformed TOML: expected '=' in inline table".into());
                }
                p = skip_toml_hspace(b, p + 1);
                p = scan_toml_value(raw, p)?;
                p = skip_toml_ws_and_comments(b, p)?;
                if p < b.len() && b[p] == b',' {
                    p = skip_toml_ws_and_comments(b, p + 1)?;
                } else if p < b.len() && b[p] == b'}' {
                    break;
                } else {
                    return Err("malformed TOML: expected ',' or '}' in inline table".into());
                }
            }
            if p >= b.len() || b[p] != b'}' {
                return Err("malformed TOML: unclosed inline table".into());
            }
            Ok(p + 1)
        }
        _ => {
            let mut end = i;
            while end < b.len()
                && !matches!(
                    b[end],
                    b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}' | b'#'
                )
            {
                end += 1;
            }
            // Space-separated local/offset datetime: YYYY-MM-DD HH:MM...
            if end - i == 10
                && b.get(end) == Some(&b' ')
                && b.get(end + 1).is_some_and(u8::is_ascii_digit)
            {
                let mut end2 = end + 1;
                while end2 < b.len()
                    && !matches!(
                        b[end2],
                        b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}' | b'#'
                    )
                {
                    end2 += 1;
                }
                end = end2;
            }
            if !valid_toml_scalar(&raw[i..end]) {
                return Err(format!("malformed TOML value '{}'", &raw[i..end]).into());
            }
            Ok(end)
        }
    }
}

fn parse_toml(raw: &str) -> Result<TomlDoc> {
    let b = raw.as_bytes();
    let mut i = 0usize;
    let mut root_stmts = Vec::new();
    let mut sections: Vec<TomlSection> = Vec::new();
    let mut seen_tables: HashSet<Vec<String>> = HashSet::new();
    let mut current_keys: HashSet<Vec<String>> = HashSet::new();

    while i < b.len() {
        let line_start = i;
        let p = skip_toml_hspace(b, i);
        if p == b.len() {
            break;
        }
        if matches!(b[p], b'#' | b'\r' | b'\n') {
            i = skip_toml_comment_eol(b, p)?;
            continue;
        }
        if b[p] == b'[' {
            let is_array = b.get(p + 1) == Some(&b'[');
            let inner_start = p + if is_array { 2 } else { 1 };
            let (after_path, path) = parse_toml_key_path(raw, inner_start)?;
            let close = skip_toml_hspace(b, after_path);
            let after_close = if is_array {
                if b.get(close..close + 2) != Some(b"]]") {
                    return Err("malformed TOML: unclosed array-of-tables header".into());
                }
                close + 2
            } else {
                if b.get(close) != Some(&b']') {
                    return Err("malformed TOML: unclosed table header".into());
                }
                close + 1
            };
            let header_line_end = skip_toml_comment_eol(b, after_close)?;
            if !is_array && !seen_tables.insert(path.clone()) {
                return Err(format!("malformed TOML: duplicate table [{}]", path.join(".")).into());
            }
            current_keys.clear();
            sections.push(TomlSection {
                is_array,
                path,
                header_start: line_start,
                last_stmt_end: header_line_end,
                stmts: Vec::new(),
            });
            i = header_line_end;
            continue;
        }

        let (after_key, key_path) = parse_toml_key_path(raw, p)?;
        if !current_keys.insert(key_path.clone()) {
            return Err(format!("malformed TOML: duplicate key '{}'", key_path.join(".")).into());
        }
        let eq_pos = skip_toml_hspace(b, after_key);
        if b.get(eq_pos) != Some(&b'=') {
            return Err("malformed TOML: expected '=' after key".into());
        }
        let val_start = skip_toml_hspace(b, eq_pos + 1);
        let val_end = scan_toml_value(raw, val_start)?;
        let stmt_end = skip_toml_comment_eol(b, val_end)?;
        let stmt = TomlStmt {
            key_path,
            val_raw: raw[val_start..val_end].to_owned(),
            line_start,
            stmt_end,
        };
        if let Some(sec) = sections.last_mut() {
            sec.last_stmt_end = stmt_end;
            sec.stmts.push(stmt);
        } else {
            root_stmts.push(stmt);
        }
        i = stmt_end;
    }

    Ok(TomlDoc {
        root_stmts,
        sections,
    })
}

fn is_memka_table(path: &[String]) -> bool {
    path.len() >= 2 && path[0] == "mcp_servers" && path[1] == "memka"
}

fn decode_toml_single_string(val_raw: &str) -> Option<String> {
    if val_raw.starts_with('"') && !val_raw.starts_with("\"\"\"") {
        scan_toml_basic_string(val_raw, 0, false)
            .ok()
            .filter(|(end, _)| *end == val_raw.len())
            .map(|(_, s)| s)
    } else if val_raw.starts_with('\'') && !val_raw.starts_with("'''") {
        scan_toml_literal_string(val_raw, 0, false)
            .ok()
            .filter(|(end, _)| *end == val_raw.len())
            .map(|(_, s)| s)
    } else {
        None
    }
}

fn trim_following_blank_line(raw: &str, pos: usize) -> usize {
    let b = raw.as_bytes();
    if b.get(pos) == Some(&b'\n') {
        pos + 1
    } else if b.get(pos..pos + 2) == Some(b"\r\n") {
        pos + 2
    } else {
        pos
    }
}

fn edit_codex_toml(raw: &str, url: Option<&str>) -> Result<Option<String>> {
    let doc = parse_toml(raw)?;

    // Refuse invalid scalar/array shapes on `mcp_servers` or `mcp_servers.memka`.
    for st in &doc.root_stmts {
        if st.key_path.as_slice() == ["mcp_servers"] {
            return Err(
                "malformed Codex config: 'mcp_servers' must be a table section, not a value".into(),
            );
        }
    }
    for sec in &doc.sections {
        if sec.is_array && (sec.path.as_slice() == ["mcp_servers"] || is_memka_table(&sec.path)) {
            return Err(
                "malformed Codex config: 'mcp_servers' cannot be an array of tables".into(),
            );
        }
    }

    let mut stray_spans: Vec<(usize, usize)> = Vec::new();
    for st in &doc.root_stmts {
        if is_memka_table(&st.key_path) {
            stray_spans.push((st.line_start, st.stmt_end));
        }
    }
    for sec in &doc.sections {
        if !sec.is_array && sec.path.as_slice() == ["mcp_servers"] {
            for st in &sec.stmts {
                if st.key_path.first().map(String::as_str) == Some("memka") {
                    stray_spans.push((st.line_start, st.stmt_end));
                }
            }
        }
    }

    let memka_sections: Vec<&TomlSection> = doc
        .sections
        .iter()
        .filter(|sec| !sec.is_array && is_memka_table(&sec.path))
        .collect();

    let Some(url) = url else {
        if memka_sections.is_empty() && stray_spans.is_empty() {
            return Ok(None);
        }
        let mut removals = stray_spans;
        for sec in memka_sections {
            removals.push((
                sec.header_start,
                trim_following_blank_line(raw, sec.last_stmt_end),
            ));
        }
        removals.sort_by_key(|(start, _)| std::cmp::Reverse(*start));
        let mut out = raw.to_owned();
        for (start, end) in removals {
            out.replace_range(start..end, "");
        }
        parse_toml(&out)?;
        return Ok(Some(out));
    };

    // No-op if already configured cleanly as `[mcp_servers.memka]\nurl = "<url>"`.
    if stray_spans.is_empty()
        && memka_sections.len() == 1
        && memka_sections[0].path.as_slice() == ["mcp_servers", "memka"]
        && memka_sections[0].stmts.len() == 1
        && memka_sections[0].stmts[0].key_path.as_slice() == ["url"]
        && decode_toml_single_string(&memka_sections[0].stmts[0].val_raw).as_deref() == Some(url)
    {
        return Ok(None);
    }

    let url_lit = serde_json::to_string(url)?;
    let primary = memka_sections
        .iter()
        .copied()
        .find(|s| s.path.as_slice() == ["mcp_servers", "memka"]);

    let mut edits: Vec<(usize, usize, String)> = stray_spans
        .into_iter()
        .map(|(s, e)| (s, e, String::new()))
        .collect();

    if let Some(sec) = primary {
        let ends_with_nl = raw[..sec.last_stmt_end].ends_with('\n');
        let block = if ends_with_nl {
            format!("[mcp_servers.memka]\nurl = {url_lit}\n")
        } else {
            format!("[mcp_servers.memka]\nurl = {url_lit}")
        };
        edits.push((sec.header_start, sec.last_stmt_end, block));
        for other in memka_sections {
            if !std::ptr::eq(other, sec) {
                edits.push((
                    other.header_start,
                    trim_following_blank_line(raw, other.last_stmt_end),
                    String::new(),
                ));
            }
        }
        edits.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
        let mut out = raw.to_owned();
        for (start, end, repl) in edits {
            out.replace_range(start..end, &repl);
        }
        parse_toml(&out)?;
        return Ok(Some(out));
    }

    for other in memka_sections {
        edits.push((
            other.header_start,
            trim_following_blank_line(raw, other.last_stmt_end),
            String::new(),
        ));
    }
    edits.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
    let mut out = raw.to_owned();
    for (start, end, repl) in edits {
        out.replace_range(start..end, &repl);
    }

    let block = format!("[mcp_servers.memka]\nurl = {url_lit}\n");
    if out.trim().is_empty() {
        if out.is_empty() {
            out = block;
        } else {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&block);
        }
    } else if out.ends_with("\n\n") || out.ends_with("\r\n\r\n") {
        out.push_str(&block);
    } else if out.ends_with('\n') {
        out.push('\n');
        out.push_str(&block);
    } else {
        out.push_str("\n\n");
        out.push_str(&block);
    }
    parse_toml(&out)?;
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(home: &Path, rel: &str, content: &str) -> PathBuf {
        let p = home.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn install_and_uninstall_across_all_five_harnesses_preserving_order_and_backups() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        let claude_orig = "{\n  \"numStartups\": 17,\n  \"mcpServers\": {\n    \"chort\": {\n      \"type\": \"http\",\n      \"url\": \"http://127.0.0.1:8787/mcp\"\n    }\n  },\n  \"theme\": \"dark\"\n}\n";
        let codex_orig = "# Codex config\nmodel = \"gpt-5.4\"\ndeveloper_instructions = \"\"\"\nKeep example:\n[mcp_servers.memka]\nurl = \"inside-multiline-string\"\n\"\"\"\n\n[mcp_servers.chort]\nurl = \"http://127.0.0.1:8787/mcp\"\n\n# Project trust\n[projects.\"/work/app\"]\ntrust_level = \"trusted\"\n";
        let cursor_orig = "{\n  \"mcpServers\": {\n    \"memka\": {\n      \"command\": \"memka\",\n      \"args\": [\"mcp\", \"--root\", \"/old\"]\n    },\n    \"genvas\": {\n      \"url\": \"http://127.0.0.1:9000/mcp\"\n    }\n  }\n}\n";
        let agy_orig = "{}\n";
        let opencode_orig = "{\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"theme\": \"opencode\"\n}\n";

        let p_claude = write_fixture(home, ".claude.json", claude_orig);
        let p_codex = write_fixture(home, ".codex/config.toml", codex_orig);
        let p_cursor = write_fixture(home, ".cursor/mcp.json", cursor_orig);
        let p_agy = write_fixture(home, ".gemini/config/mcp_config.json", agy_orig);
        let p_opencode = write_fixture(home, ".config/opencode/opencode.json", opencode_orig);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&p_claude, fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(&p_codex, fs::Permissions::from_mode(0o640)).unwrap();
        }

        // 1. Dry-run preview touches no files and creates no backups.
        let dry = run_in(home, Action::Install, DEFAULT_URL, &Harness::ALL, false).unwrap();
        assert!(dry.iter().all(|(_, o)| *o == Outcome::WouldChange));
        assert_eq!(fs::read_to_string(&p_claude).unwrap(), claude_orig);
        assert!(!backup_path(&p_claude).unwrap().exists());

        // 2. Apply installs/updates memka across all 5 harnesses and creates first-touch backups.
        let applied = run_in(home, Action::Install, DEFAULT_URL, &Harness::ALL, true).unwrap();
        assert!(applied.iter().all(|(_, o)| *o == Outcome::Changed));

        // Re-running with same URL is an idempotent no-op.
        let again = run_in(home, Action::Install, DEFAULT_URL, &Harness::ALL, true).unwrap();
        assert!(again.iter().all(|(_, o)| *o == Outcome::Unchanged));

        // Verify Claude: exact key order preserved (`numStartups` -> `mcpServers` -> `theme`), type="http".
        let claude_after = fs::read_to_string(&p_claude).unwrap();
        assert!(
            claude_after.find("\"numStartups\"").unwrap()
                < claude_after.find("\"mcpServers\"").unwrap()
        );
        assert!(
            claude_after.find("\"mcpServers\"").unwrap() < claude_after.find("\"theme\"").unwrap()
        );
        let claude_v: Value = serde_json::from_str(&claude_after).unwrap();
        assert_eq!(
            claude_v["mcpServers"]["memka"],
            json!({"type": "http", "url": DEFAULT_URL})
        );
        assert_eq!(
            claude_v["mcpServers"]["chort"]["url"],
            "http://127.0.0.1:8787/mcp"
        );

        // Verify Codex: multiline string & comments untouched, [mcp_servers.memka] added cleanly.
        let codex_after = fs::read_to_string(&p_codex).unwrap();
        assert!(codex_after.contains("url = \"inside-multiline-string\""));
        assert!(codex_after.contains("# Project trust\n[projects.\"/work/app\"]"));
        assert!(codex_after.contains("[mcp_servers.memka]\nurl = \"http://127.0.0.1:8001/mcp\"\n"));

        // Verify Cursor: memka updated in place before genvas.
        let cursor_after = fs::read_to_string(&p_cursor).unwrap();
        assert!(cursor_after.find("\"memka\"").unwrap() < cursor_after.find("\"genvas\"").unwrap());
        let cursor_v: Value = serde_json::from_str(&cursor_after).unwrap();
        assert_eq!(cursor_v["mcpServers"]["memka"], json!({"url": DEFAULT_URL}));
        assert_eq!(
            cursor_v["mcpServers"]["genvas"]["url"],
            "http://127.0.0.1:9000/mcp"
        );

        // Verify AGY: created mcpServers.memka inside `{}`.
        let agy_v: Value = serde_json::from_str(&fs::read_to_string(&p_agy).unwrap()).unwrap();
        assert_eq!(agy_v["mcpServers"]["memka"], json!({"url": DEFAULT_URL}));

        // Verify OpenCode v2: created mcp.servers.memka with type="remote".
        let oc_v: Value = serde_json::from_str(&fs::read_to_string(&p_opencode).unwrap()).unwrap();
        assert_eq!(
            oc_v["mcp"]["servers"]["memka"],
            json!({"type": "remote", "url": DEFAULT_URL})
        );
        assert_eq!(oc_v["theme"], "opencode");

        // 3. Second touch (URL update) preserves original first-touch `.memka.bak` backup and permissions!
        let custom_url = "http://127.0.0.1:9123/mcp";
        run_in(home, Action::Install, custom_url, &Harness::ALL, true).unwrap();
        assert_eq!(
            fs::read_to_string(backup_path(&p_claude).unwrap()).unwrap(),
            claude_orig
        );
        assert_eq!(
            fs::read_to_string(backup_path(&p_codex).unwrap()).unwrap(),
            codex_orig
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&p_claude).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&p_codex).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }

        // 4. Uninstall removes ONLY memka, keeping sibling servers, keys, and comments intact.
        let removed = run_in(home, Action::Uninstall, DEFAULT_URL, &Harness::ALL, true).unwrap();
        assert!(removed.iter().all(|(_, o)| *o == Outcome::Changed));
        let removed_again =
            run_in(home, Action::Uninstall, DEFAULT_URL, &Harness::ALL, true).unwrap();
        assert!(removed_again.iter().all(|(_, o)| *o == Outcome::Unchanged));

        let claude_un: Value =
            serde_json::from_str(&fs::read_to_string(&p_claude).unwrap()).unwrap();
        assert!(claude_un["mcpServers"].get("memka").is_none());
        assert_eq!(
            claude_un["mcpServers"]["chort"]["url"],
            "http://127.0.0.1:8787/mcp"
        );
        let cursor_un: Value =
            serde_json::from_str(&fs::read_to_string(&p_cursor).unwrap()).unwrap();
        assert!(cursor_un["mcpServers"].get("memka").is_none());
        assert_eq!(
            cursor_un["mcpServers"]["genvas"]["url"],
            "http://127.0.0.1:9000/mcp"
        );
        let agy_un: Value = serde_json::from_str(&fs::read_to_string(&p_agy).unwrap()).unwrap();
        assert_eq!(agy_un["mcpServers"], json!({}));
        let oc_un: Value = serde_json::from_str(&fs::read_to_string(&p_opencode).unwrap()).unwrap();
        assert_eq!(oc_un["mcp"]["servers"], json!({}));

        let codex_un = fs::read_to_string(&p_codex).unwrap();
        assert!(codex_un.contains("url = \"inside-multiline-string\""));
        assert!(!codex_un.contains("http://127.0.0.1:9123/mcp"));
        assert!(codex_un.contains("[mcp_servers.chort]"));
        assert!(codex_un.contains("# Project trust\n[projects.\"/work/app\"]"));
    }

    #[test]
    fn skips_missing_harnesses_supports_only_filter_legacy_opencode_and_refuses_malformed() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        // Empty home -> all 5 cleanly skipped, zero files created.
        let res = run_in(home, Action::Install, DEFAULT_URL, &Harness::ALL, true).unwrap();
        assert!(res.iter().all(|(_, o)| *o == Outcome::SkippedMissing));

        // Legacy OpenCode v1 layout (`mcp.<server>` directly under `mcp`).
        let oc = write_fixture(
            home,
            ".config/opencode/opencode.json",
            "{\n  \"mcp\": {\n    \"other\": {\n      \"type\": \"remote\",\n      \"url\": \"http://127.0.0.1:7777/mcp\"\n    }\n  }\n}\n",
        );
        let only = parse_only_list(&["opencode,cursor".into()]).unwrap();
        assert_eq!(only, vec![Harness::Cursor, Harness::OpenCode]);
        let r = run_in(home, Action::Install, DEFAULT_URL, &only, true).unwrap();
        assert_eq!(
            r,
            vec![
                (Harness::Cursor, Outcome::SkippedMissing),
                (Harness::OpenCode, Outcome::Changed)
            ]
        );
        let oc_v: Value = serde_json::from_str(&fs::read_to_string(&oc).unwrap()).unwrap();
        assert_eq!(
            oc_v["mcp"]["memka"],
            json!({"type": "remote", "url": DEFAULT_URL})
        );
        assert_eq!(oc_v["mcp"]["other"]["url"], "http://127.0.0.1:7777/mcp");

        // Codex subtable cleanup when migrating old `[mcp_servers.memka]` + `[mcp_servers.memka.env]`.
        let codex = write_fixture(
            home,
            ".codex/config.toml",
            "[mcp_servers.memka]\ncommand = \"memka\"\nargs = [\n  \"mcp\",\n  \"--root\",\n  \"/notes\"\n]\n\n[mcp_servers.memka.env]\nRUST_LOG = \"info\"\n\n# Keep footer\n[features]\nfast = true\n",
        );
        run_in(home, Action::Install, DEFAULT_URL, &[Harness::Codex], true).unwrap();
        let codex_after = fs::read_to_string(&codex).unwrap();
        assert!(!codex_after.contains("command ="));
        assert!(!codex_after.contains("[mcp_servers.memka.env]"));
        assert!(codex_after.contains("# Keep footer\n[features]\nfast = true\n"));

        // Malformed JSON and malformed TOML are refused without touching disk.
        let bad_json = write_fixture(home, ".claude.json", "{\"mcpServers\": {bad}");
        assert!(run_in(home, Action::Install, DEFAULT_URL, &[Harness::Claude], true).is_err());
        assert_eq!(
            fs::read_to_string(&bad_json).unwrap(),
            "{\"mcpServers\": {bad}"
        );
        assert!(!backup_path(&bad_json).unwrap().exists());

        for bad_toml in [
            "[unclosed",
            "bare_line_without_equals",
            "url = \"unterminated",
            "arr = [1, 2",
            "bad_val = unquoted_word",
            "[mcp_servers.memka]\nurl = \"http://127.0.0.1:8001/mcp\"\n[mcp_servers.memka]\nurl = \"http://127.0.0.1:8001/mcp\"\n",
        ] {
            fs::write(&codex, bad_toml).unwrap();
            assert!(
                run_in(home, Action::Install, DEFAULT_URL, &[Harness::Codex], false).is_err(),
                "expected refusal for malformed TOML: {bad_toml}"
            );
        }

        // Invalid URL and unknown harness rejected cleanly.
        assert!(run_in(home, Action::Install, "ftp://bad", &[], false).is_err());
        assert!(parse_only_list(&["unknown".into()]).is_err());
    }
}
