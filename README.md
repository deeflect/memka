<p align="center">
  <a href="https://memka.dev">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="assets/logo-lockup-dark.svg">
      <source media="(prefers-color-scheme: light)" srcset="assets/logo-lockup-light.svg">
      <img alt="Memka" src="assets/logo-lockup-light.svg" height="44">
    </picture>
  </a>
</p>

<p align="center">
  <strong>Local Markdown memory for coding agents.</strong><br>
  3.48 MB (3.32 MiB) Rust binary · 0.146 ms POPCNT search · 5 MCP tools (2.5 KB schema) · Zero GPUs · Apache-2.0
</p>

<p align="center">
  <a href="https://memka.dev">Website</a> ·
  <a href="https://memka.dev/docs/">Docs</a> ·
  <a href="https://memka.dev/vs/basic-memory/">Benchmarks</a> ·
  <a href="https://github.com/deeflect/memka/releases">Releases</a>
</p>

<p align="center">
  <a href="https://memka.dev">
    <img src="assets/og-home.png" alt="Memka — 0.146 ms local Markdown memory" width="100%">
  </a>
</p>

Memka is a 3.48 MB (3.32 MiB) Rust CLI and MCP server for local Markdown memory for coding agents like Claude Code, Codex, Cursor, and Antigravity. It stores memory as plain `.md` files with `[[wikilinks]]` and works offline with zero GPUs, zero vector databases, zero Python, and zero API keys. It exposes 5 MCP tools in a 2.5 KB schema, compared with 12 tools and 40.5 KB elsewhere.

---

## Why I built this

I built Memka because local agent memory stacks had grown to 409–514 MB. A cold reindex takes **0.194 s** here instead of **121.7 s**, raw search lands at **0.146 ms p50** and **2.02 ms via stdio MCP** instead of **56.94 ms** through Basic Memory MCP, and the whole engine stays in one small binary. I wanted memory that lives in files I can read, diff, and back up without installing a database or paying for an API. Licensed under **Apache-2.0**.

<p align="center">
  <a href="https://memka.dev/vs/basic-memory/">
    <img src="assets/og-vs-basic-memory.png" alt="Memka vs Basic Memory — 117x smaller" width="100%">
  </a>
</p>

| Metric | Memka | Basic Memory (measured) | Difference |
| :--- | :--- | :--- | :--- |
| **Install footprint** | **3.48 MB (3.32 MiB)** | 409–514 MB | **117× smaller** |
| **Static Docker image** | **3.85 MB** (`FROM scratch`, `docker image ls`) | Multi-hundred MB Python | Zero OS layer |
| **Warm search (raw p50)** | **0.114 ms local / 0.146 ms HTTP** (`tests/http.rs`) | — | Sub-millisecond |
| **Warm search (stdio MCP p50)** | **2.02 ms** | 56.94 ms | **28× faster** |
| **Cold vault reindex (601 notes)** | **0.194 s** | 121.69 s | **628× faster** |
| **MCP `tools/list` schema** | **2,582 B (5 tools)** | 40,527 B (12 tools, `tools/list`) | **15.7× smaller** |
| **Index on disk** | **9.73 MB** | 38.93 MB (SQLite + WAL) | **4× smaller** |
| **License** | **Apache-2.0** | AGPL-3.0 | Permissive |

> Measured on a 601-note real Markdown vault (2,172 observations, 292 resolved wikilink edges). Reproduction scripts live in [`bench/`](bench/README.md). Full comparisons against Basic Memory, Mem0, Zep, and Letta are at [memka.dev/vs/](https://memka.dev/vs/).

---

## Install

Requires Rust 1.89+ to build from source, or grab a prebuilt binary from [Releases](https://github.com/deeflect/memka/releases).

```sh
cargo install memka
```

Or build from a local checkout:

```sh
cargo install --path .
```

Index any folder of Markdown notes (Obsidian, Basic Memory, or plain `.md` files) and search right away:

```sh
memka index ~/notes
memka search "popcnt index" --root ~/notes --top-k 5 --budget-tokens 800
memka mcp --root ~/notes
```

### Docker (`3.85 MB` `FROM scratch`)

```sh
docker run -d --name memka --restart unless-stopped \
  --user "$(id -u):$(id -g)" \
  -p 127.0.0.1:8001:8000 \
  -v "$VAULT:/data" \
  ghcr.io/deeflect/memka:latest
```

Streamable HTTP MCP listens at `http://127.0.0.1:8001/mcp` (`GET /healthz` returns live note count and version; `POST /hint` returns prompt-scoped `<memory-hints>`). The container runs as non-root UID `65532` by default; pass `--user "$(id -u):$(id -g)"` when bind-mounting a host-owned vault. Set `MEMKA_TOKEN=<secret>` to require `Authorization: Bearer <secret>` on `/mcp` and `/hint` (and optionally `MEMKA_HTTP_TIMEOUT_MS` in `1..=300000`, default `10000`). Bind to `127.0.0.1` behind Tailscale Serve or a private proxy for remote agents (if proxying to `127.0.0.1`, rewrite `Host` to `localhost` or `127.0.0.1:<port>`).

---

## MCP Setup

Memka speaks MCP protocol versions `2024-11-05`, `2025-03-26`, `2025-06-18`, and `2025-11-25` over **stdio** and **Streamable HTTP**.

**Claude Code / Cursor / Antigravity (`.mcp.json` or `~/.claude.json`):**

```json
{
  "mcpServers": {
    "memka": {
      "command": "memka",
      "args": ["mcp", "--root", "/absolute/path/to/notes"]
    }
  }
}
```

**Codex (`~/.codex/config.toml`):**

```toml
[mcp_servers.memka]
command = "memka"
args = ["mcp", "--root", "/absolute/path/to/notes"]
```

**Streamable HTTP (local daemon / self-hosted):**

Start `memka serve --root ~/notes` (default `127.0.0.1:8001`), then wire your installed coding harnesses (`claude`, `codex`, `cursor`, `agy`, `opencode`) in place:

```sh
memka install                 # dry-run preview across detected harnesses
memka install --apply         # atomic update + first-touch <config>.memka.bak backup
memka install --url http://127.0.0.1:8001/mcp --only claude,codex --apply
memka uninstall --apply       # remove only the memka entry
```

`memka install` skips missing harness configs cleanly, refuses malformed JSON/TOML, preserves key order, comments, and file permissions, and writes entries like:

```json
{
  "mcpServers": {
    "memka": {
      "type": "http",
      "url": "http://127.0.0.1:8001/mcp"
    }
  }
}
```

---

## Five MCP Tools (`2.5 KB` total schema)

<p align="center">
  <a href="https://memka.dev/docs/#tools">
    <img src="assets/og-docs.png" alt="Memka Five MCP Tools — mem_search, mem_read, mem_write, mem_edit, mem_context" width="100%">
  </a>
</p>

| Tool | What it does | Key guards & features |
| :--- | :--- | :--- |
| **`mem_search`** | Rank vault excerpts by meaning & keywords | `top_k`, `budget_tokens`, `half_life_days`, `project`, `note_type`; demotes superseded notes by default |
| **`mem_read`** | Read by path, permalink, `memory://` URI, or title | Returns full-file SHA-256 checksum; supports `section`, `start_line`/`end_line`, `max_tokens` |
| **`mem_write`** | Create or replace a Markdown note | `expected_checksum` overwrite guard, atomic `supersedes` linking, credential check (`allow_secrets`) |
| **`mem_edit`** | Patch a note in place or delete it | `append`, `prepend`, `find_replace`, `replace_section`, `set_metadata`, `delete`; respects `locked` notes |
| **`mem_context`** | Follow incoming & outgoing `[[wikilinks]]` | Up to 3 hops across wikilinks, typed relations, and relative links; also lists `projects` and `recent` |

Full parameter schemas and CLI reference (`index`, `add`, `search`, `hint --stdin`, `mcp`, `serve`, `install`, `uninstall`) are at **[memka.dev/docs/](https://memka.dev/docs/)**.

---

## How it works

Memka indexes plain Markdown and resolves `[[wikilinks]]` into a one-hop graph. Search combines **512-bit POPCNT Hamming signatures**, **BM25+**, and **corpus-fitted SVD** for private project jargon, backed by a baked **4-bit English WordPiece lexicon** of 26,503 tokens. The result is local retrieval without a vector database, ONNX download, or API call. Both the CLI and MCP server live in the same executable.

- **Formats:** Markdown with YAML frontmatter (indexed as one note document), plain Markdown split by headings, plain text/email paragraphs, and JSONL/NDJSON records (`{"id", "ts", "text", "tags"?, "source"?}` with unique IDs per file; `ts` accepts Unix seconds, RFC 3339, or `YYYY-MM-DD`). Allowed extensions: extensionless UTF-8, `.md`, `.markdown`, `.txt`, `.eml`, `.email`, `.briefing`, `.log`, `.jsonl`, `.ndjson`. Dotfiles, dot-directories, and symlinks are skipped.
- **Freshness:** Verifies source mtimes/sizes/inodes on each operation (`memka serve` uses `inotify` on Linux local filesystems and a short `MEMKA_REFRESH_SECS` TTL cache—default `5`s, `0` to disable—with immediate invalidation on local `mem_write`/`mem_edit`/`add` mutations on macOS and other platforms) and keeps an atomic snapshot plus append-only `added.jsonl` journal inside `.memka/`. Back up `.memka/added.jsonl` alongside your `.md` files if you use `memka add`.
- **Hooks (`POST /hint` & `--stdin`):** `POST /hint` on `memka serve` accepts `{"prompt": "...", "cwd": "/optional/dir", "budget_bytes": 188}` (or a plain-text prompt body) under the same loopback `Host`/`Origin` and `MEMKA_TOKEN` `Bearer` guards as `/mcp`, returning `{"hints": "<memory-hints>\n...\n</memory-hints>"}` (or `{"hints": ""}` when nothing matches). For serverless setups, `memka hint --stdin --root DIR` keeps one snapshot resident and reads one JSON line per turn — a JSON string (`"your prompt"`) returns a JSON-encoded hint string in **0.22 ms p50**, and JSON `null` refreshes the store and replies `""`.

---

## Verify & Develop

```sh
cargo test --release
```

To regenerate the embedded 4-bit WordPiece lexicon from pinned upstream files (requires Python 3 + NumPy and network access to Hugging Face unless `.local/model/tokenizer.json` and `.local/model/model.safetensors` are already cached):

```sh
python3 tools/build_lexicon.py
```

Run `memka --notice` for third-party attributions (`popgrep`, `potion-base-8M` / Model2Vec, `rust-stemmers`).

---

## License

Apache License 2.0 — see [LICENSE](LICENSE) and [NOTICE](NOTICE).

<p align="center">
  <a href="https://memka.dev">
    <img src="assets/footer-poster.png" alt="MEMKA — memka.dev" width="100%">
  </a>
</p>
