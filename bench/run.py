"""Build with cargo build --release --bins --examples before running this script."""
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import tempfile
import time

from generate import generate

ROOT = Path(__file__).resolve().parents[1]
RELEASE = Path(os.getenv("CARGO_TARGET_DIR", ROOT / "target")) / "release"
BIN = RELEASE / "memka"


def duration(action):
    start = time.perf_counter_ns()
    result = action()
    return (time.perf_counter_ns()-start)/1e6, result


def summarize(samples):
    ordered = sorted(samples)
    return {name: ordered[int((len(ordered)-1)*fraction+0.5)]
            for name, fraction in [("p50_ms", 0.5), ("p95_ms", 0.95), ("max_ms", 1)]}


def cli(*args):
    return subprocess.check_output([BIN, *args], text=True)


def operations(root):
    # Measure after scoring. A different directory holds each size's journal.
    with subprocess.Popen(
        [BIN, "mcp", "--root", root],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as server:
        def send(msg):
            server.stdin.write(json.dumps({"jsonrpc": "2.0", **msg}) + "\n")
            server.stdin.flush()

        def call(method, params):
            send({"id": 1, "method": method, "params": params})
            return json.loads(server.stdout.readline())["result"]

        succeeded = False
        try:
            call(
                "initialize",
                {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "bench", "version": "1"},
                },
            )
            send({"method": "notifications/initialized"})
            times = []
            mcp = []
            kwargs = {"name": "mem_search", "arguments": {"query": "fjordberry", "top_k": 5}}
            for i in range(31):
                elapsed, ident = duration(
                    lambda idx=i: cli("add", "--root", root, "--text", f"fjordberry handoff {idx}")
                )
                times.append(elapsed)
                elapsed, result = duration(lambda: call("tools/call", kwargs))
                mcp.append(elapsed)
                hits = json.loads(result["content"][0]["text"])
                if i == 0:
                    assert hits[0]["id"] == ident.strip()
            cold_search = [
                duration(lambda: cli("search", "Kestrel", "--json", "--root", root))[0]
                for _ in range(7)
            ]
            succeeded = True
            return {
                "cli_add": summarize(times),
                "mcp_search_with_refresh": summarize(mcp),
                "cli_search_with_startup": summarize(cold_search),
            }
        finally:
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


def main():
    local = ROOT / ".local"
    local.mkdir(exist_ok=True)
    out = {"platform":f"{platform.system()} {platform.release()} {platform.machine()}",
           "rustc":subprocess.check_output(["rustc","-V"],text=True).strip(),
           "binary_bytes":{name:p.stat().st_size for name,p in [
               ("memka",BIN),("bm25",RELEASE/"examples/bm25"),("substring",RELEASE/"examples/grep")]},
           "sizes":[]}
    with tempfile.TemporaryDirectory(dir=local) as tmp:
        for n in [10000,50000]:
            path = Path(tmp)/str(n)
            generate(n,path)
            result = json.loads(subprocess.check_output([RELEASE/"examples/measure",path],text=True))
            assert result["memories"] == n
            result["corpus_sha256"]=hashlib.sha256((path/"corpus/sessions.jsonl").read_bytes()).hexdigest()
            result["queries_sha256"]=hashlib.sha256((path/"queries.json").read_bytes()).hexdigest()
            result["operations"]=operations(path/"corpus")
            out["sizes"].append(result)
    path = ROOT/"bench/results.json"
    path.write_text(json.dumps(out, indent=2)+"\n")
    assert out["binary_bytes"]["memka"] <= 4.5 * 1024**2
    frozen = [
        (55, "2d334e4fd64610df6dcc99de836859e17d4b3d7127ecdbd3262ce836b69d7ad1"),
        (54, "3e97cc97faca7f5c060b9aa7a8d978369a5f14503805d91a926a4a67b3152cc4"),
    ]
    for row, (minimum, corpus_hash) in zip(out["sizes"], frozen, strict=True):
        assert row["corpus_sha256"] == corpus_hash
        assert row["queries_sha256"] == "4a7be612c6ab65984c5a20c6ec2949663d23346e5d06fee1dbefe6b8c848c760"
        assert row["memka"]["quality"]["all"]["hits_at_5"] >= minimum
        assert row["memka"]["query_p50_ms"] < 0.5
    print(path)


if __name__ == "__main__":
    main()
