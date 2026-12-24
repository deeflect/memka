"""Compare the installed local Basic Memory and Memka on disposable vault copies."""
import contextlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time

from run import BIN, RELEASE, ROOT, duration


def request(server, method, params):
    msg = dict(jsonrpc="2.0", id=1, method=method, params=params)
    server.stdin.write(json.dumps(msg) + "\n")
    server.stdin.flush()
    for line in server.stdout:
        reply = json.loads(line)
        if reply.get("id") == 1:
            return reply["result"], len(line.rstrip("\n").encode())
    raise RuntimeError("MCP server closed its output")


def close_child(server, succeeded):
    if server.stdin:
        try:
            server.stdin.close()
        except BrokenPipeError:
            pass
    try:
        rc = server.wait(timeout=10)
    except subprocess.TimeoutExpired:
        server.kill()
        server.wait(timeout=5)
        raise
    finally:
        if server.stdout:
            server.stdout.close()
    if succeeded:
        assert rc == 0


def measure_mcp(command, env, queries, tool, args, working):
    with subprocess.Popen(command, text=True, env=env, cwd=working,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as server:
        succeeded = False
        try:
            request(server, "initialize", dict(protocolVersion="2025-11-25", capabilities={},
                                               clientInfo=dict(name="bench", version="1")))
            server.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
            schema, size = request(server, "tools/list", {})
            assert tool in {entry["name"] for entry in schema["tools"]}
            samples = []
            for rep in range(6):
                for query in queries:
                    elapsed, (result, _) = duration(
                        lambda q=query: request(
                            server,
                            "tools/call",
                            {"name": tool, "arguments": {"query": q, **args}},
                        )
                    )
                    assert result["content"] and not result.get("isError")
                    if rep:
                        samples.append(elapsed)
            succeeded = True
            return dict(tools_list_bytes=size, warm_mcp_search_p50_ms=statistics.median(samples),
                        mcp_samples=len(samples))
        finally:
            close_child(server, succeeded)


def measure_hint(vault, queries):
    cmd = [BIN, "hint", "--root", vault, "--cwd", "/work/vesper"]
    fresh = []
    for _ in range(5):
        for query in queries:
            elapsed, output = duration(
                lambda q=query: subprocess.check_output([*cmd[:2], q, *cmd[2:]])
            )
            assert 0 < len(output) <= 600
            fresh.append(elapsed)
    with subprocess.Popen([*cmd[:2], "--stdin", *cmd[2:]], text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as server:
        succeeded = False
        try:
            samples = []
            for rep in range(32):
                for query in queries:
                    start = time.perf_counter_ns()
                    server.stdin.write(json.dumps(query) + "\n")
                    server.stdin.flush()
                    output = json.loads(server.stdout.readline())
                    elapsed = (time.perf_counter_ns() - start) / 1e6
                    assert 0 < len(output.encode()) <= 600
                    if rep:
                        samples.append(elapsed)
            succeeded = True
        finally:
            close_child(server, succeeded)
    return dict(cli_hint_p50_ms=statistics.median(fresh),
                resident_hint_roundtrip_p50_ms=statistics.median(samples))


def compare(source, tmp):
    vault = tmp / "memka"
    shutil.copytree(source, vault, ignore=lambda d, names: [
        n for n in names if n.startswith(".") or (Path(d) / n).is_symlink()])
    baseline = tmp / "basic-memory"
    shutil.copytree(vault, baseline)
    state = tmp / "state"
    cache = state / "fastembed_cache"
    shutil.copytree(Path.home() / ".basic-memory/fastembed_cache", cache)
    env = dict(os.environ, BASIC_MEMORY_HOME=str(baseline), BASIC_MEMORY_CONFIG_DIR=str(state),
               BASIC_MEMORY_AUTO_UPDATE="false", BASIC_MEMORY_FORCE_LOCAL="true",
               BASIC_MEMORY_SYNC_CHANGES="false", BASIC_MEMORY_SEMANTIC_SEARCH_ENABLED="true",
               FASTEMBED_CACHE_PATH=str(cache), HF_HUB_OFFLINE="1", HF_HOME=str(tmp / "hf"),
               XDG_CACHE_HOME=str(tmp / "cache"), PYTHONDONTWRITEBYTECODE="1")
    build, _ = duration(lambda: subprocess.run(
        ["basic-memory", "reindex", "--full", "-p", "main"], env=env, cwd=tmp, check=True))
    pop = json.loads(subprocess.check_output([RELEASE / "examples/vault", vault]))
    queries = pop["queries"]
    base = measure_mcp(["basic-memory", "mcp"], env, queries, "search_notes", {"project": "main"}, tmp)
    pop.update(measure_mcp([BIN, "mcp", "--root", vault], env, queries, "mem_search", {"top_k": 10}, tmp))
    pop.update(measure_hint(vault, queries))
    pop["binary_bytes"] = BIN.stat().st_size
    with contextlib.closing(sqlite3.connect(f"file:{state}/memory.db?mode=ro", uri=True)) as db:
        for key, table in [("notes", "entity"), ("observations", "observation"),
                           ("resolved_edges", "relation where to_id is not null")]:
            base[key] = db.execute(f"select count(*) from {table}").fetchone()[0]
    install = Path(shutil.which("basic-memory")).resolve().parents[1]
    if not (install / "pyvenv.cfg").is_file():
        raise ValueError("install size comparison requires an isolated Basic Memory virtualenv")
    base.update(cold_reindex_cli_ms=build, projects_inferred_notes=0,
                db_and_wal_bytes=sum(p.stat().st_size for p in [state/"memory.db", state/"memory.db-wal"]
                                     if p.exists()),
                installation_file_bytes=sum(p.stat().st_size for p in install.rglob("*")
                                            if p.is_file() and not p.is_symlink()))
    assert pop["tools_list_bytes"] <= 6144
    assert pop["resident_hint_roundtrip_p50_ms"] < 1
    return dict(memka=pop, basic_memory_local=base,
                basic_memory_supplied=dict(tools_list_bytes=26362, installation_mb=514, db_and_wal_mb=36))


if __name__ == "__main__":
    parent = Path("/tmp/memka-real-vault-bench")
    parent.mkdir(mode=0o700, exist_ok=True)
    if parent.is_symlink() or parent.stat().st_uid != os.getuid():
        raise ValueError("benchmark parent must be a private, owned directory")
    with tempfile.TemporaryDirectory(prefix=".run-", dir=parent) as temp:
        result = compare(Path(sys.argv[1]).resolve(), Path(temp))
    (ROOT / "bench/real-vault.json").write_text(json.dumps(result, indent=2) + "\n")
