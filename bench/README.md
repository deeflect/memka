# Retrieval benchmark

From the repository root, run

```sh
cargo build --release --bins --examples
python3 bench/run.py
```

The generator creates UTF-8 JSONL under a private temporary directory in `.local/`. The run writes `bench/results.json` with corpus hashes, individual gold ranks, per-category scores, latency, compiler version, and exact executable sizes.

Both sizes use a fixed random seed, 20 engineering scenarios, six recurring projects, and shuffled opaque memory IDs. Gold decisions compete with mail, incident reports, sessions, related observations, review agendas, shared-person distractors and repeated status templates. The larger corpus adds more distractors. Sources and tags are searchable. The query file and relevance labels live outside the indexed directory.

The 60 queries have one designated answer each. Twenty ask for a named handoff, 20 paraphrase a decision, and 20 request an assignee's outcome across meeting and decision records. The evaluator checks disjoint words and disjoint tokenizer output for each paraphrase and its answer, including source and tags. For each cross-note query it checks the named location in the meeting, the absence of that location in the answer, and a shared handle between the two. Related discussions that fail to give the designated answer earn zero credit.

The engine combines a fixed English lexicon with associations fitted on the corpus. The lexicon builder reads only the pinned upstream tokenizer and weights. During development an earlier set of phrasings exposed weak graph ranking and zero top-five conceptual hits. The frozen query file uses different phrasings on the same scenarios as `development.tsv`. Ranking changes for the lexicon upgrade used the development phrasings. The frozen set was scored once per size after the ranking was fixed. A separate four-topic diagnostic tested rare-term weighting. These synthetic cases measure retrieval on this generator. A real personal archive would provide independent evidence of generalization.

All methods receive the same shuffled records. BM25+ uses the production tokenizer and length normalization. The substring comparator scans lowercased text, source and tags, and ranks by the number of distinct query tokens present. Ties retain corpus order. Each baseline has its own release executable built with the same profile. The executable sizes measure different feature sets.

Cold build starts with source parsing and no reusable index. For memka it includes the fitted model and synchronized snapshot write. BM25 builds its postings in RAM. The substring scan prepares its lowercase strings in RAM. The OS filesystem cache may be warm. Query latency times ranking and top-ten selection in one process over seven passes in rotating order after an untimed pass. Recency is off. Each operational measurement follows quality scoring and reports process startup or MCP round trip separately. Add latency includes launching the CLI and syncing the journal. The MCP timing uses one fresh-jargon query across 31 appends. This benchmark stores the records in a single source file. Freshness checks over many files have additional filesystem cost.

## Real vault

Build the release binaries and examples above. Run `python3 bench/real.py /path/to/vault` with the local Basic Memory CLI installed in a virtualenv (`pyvenv.cfg` present) and its cached embedding model at `~/.basic-memory/fastembed_cache` (indexed with `-p main`). Note that `bench/vault.rs` hardcodes five project prompts (`Relay Bot`, `Bramble power markets`, `Vesper design canvas`, `Foundry Lab animation`, `Harbor project workflow`) and asserts each returns a non-empty `[decision]`/`[gotcha]` hint, so running against a different vault requires updating `bench/vault.rs` prompts. This benchmark makes private copies under `/tmp/memka-real-vault-bench`, configures a fresh local Basic Memory database there and removes the copies on exit. It writes aggregate measurements to `bench/real-vault.json`.

The five project prompts run through both stdio servers. Warm MCP timings include protocol I/O and freshness checks. The Rust example also measures ranking and hint formatting in process. Fresh CLI hints include startup and snapshot loading. Resident hints include stdin/stdout I/O after one warm-up pass. An edge is a distinct resolved source, target and authored relation type. Project inference counts notes that acquired a project from their directory. The Basic Memory installation size sums regular files in its virtualenv. The supplied deployment figures are recorded separately from the locally installed edition. Note: HTTP loopback p50 is printed by `cargo test --release --test http -- --nocapture`, and Docker image size comes from `docker image ls`.
