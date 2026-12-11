"""Deterministic synthetic corpus. The query file is read only after corpus generation."""
import hashlib
import json
import random
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOPICS = [line.split('\t') for line in (HERE / "topics.tsv").read_text().splitlines()]
OBS = [line.split("\t") for line in (HERE / "observations.tsv").read_text().splitlines()]
PROJECTS = "Kestrel CoreKernel Vesper Bramble Tresillo Briefing".split()
OWNERS = "fern ivo noor zia ari ves rue sam lux ren teo jan kit lea kay max tai eli sky sol".split()
# Operating details are independent of the query file.
SUBJECTS = ("settlement rollback,custody,rollout,escalation,ownership,collection,threshold,"
            "dispatch,compatibility,review,renderer,playback,cutover,parsing,handover,"
            "fallback,scheduling,retention,verification,rollover").split(',')
RULES = [
    "Record reversals in the merchant ledger.", "Name a second custodian for offline copies.",
    "Start the deployment in the smallest region.", "Page the release owner after two failed probes.",
    "Route tickets to the mail team.", "Write missing spans into the collector report.",
    "Notify support above the latency ceiling.", "Send replica reports through the on-call channel.",
    "Publish the schema contract with each release.", "Route removal requests to the privacy reviewer.",
    "Track frame timings on low-memory devices.", "Check stereo playback on the reference monitor.",
    "Publish the change window before rotating credentials.", "Retain punctuation in the debug listing.",
    "Wait for the old writer to acknowledge receipt.", "Test both paths during maintenance.",
    "Batch timer changes through the scheduler.", "Add a deletion control to the draft editor.",
    "Compare the two output digests before promotion.", "Record both transition dates in the fixture.",
]
ROOMS = "cedar elm birch hazel ash yew oak pine beech alder".split()
SOURCES = ["mail", "meeting", "decision", "agent", "briefing", "notes"]
TEMPLATES = [
    "Mail from @{owner}: {project} needs a second opinion on {area}. Check {file} before the {room} review.",
    "In the {room} meeting, @{owner} deferred {area} for {project}. Attach measurements from {file}.",
    "Agent session {ticket}: inspected {file} on {project}; {area} still needs a reproduction from @{owner}.",
    "Decision on {project}: archive {file} after the {area} review. @{owner} will check the {room} copy.",
    "Briefing for @{owner}: confirm the {area} estimate against {project} before closing ticket {ticket}.",
    "{project} handoff in {room}: {area} remains pending. Contact @{owner} with notes from {file}.",
    "From: @{owner}\nSubject: {project} {area}\nThe test run in {room} is attached to {file}.",
]
def key(label):
    return hashlib.blake2s(label.encode(), digest_size=10).hexdigest()

def generate(n, out):
    rng = random.Random(82391)
    rows = []
    def add(label, text, source, tags=()):
        rows.append(dict(id=key(label), text=text, source=source, tags=list(tags),
                         ts=1710000000 + rng.randrange(730 * 86400)))
    for i,(area,tool,answer,ctx1,ctx2,city,followup) in enumerate(TOPICS):
        project = PROJECTS[i % len(PROJECTS)]
        owner = OWNERS[i]
        add(f"exact{i}", f"{project}: {tool} {SUBJECTS[i]}. {RULES[i]}", "handoff")
        add(f"concept{i}", answer, "decision")
        add(f"bridge{i}", f"{city} {area} follow-up: @{owner} took the action from {project}.", "meeting")
        add(f"graph{i}", f"@{owner} signed off. {followup}", "mail")
        add(f"ctx-a{i}", ctx1, "engineering")
        add(f"ctx-b{i}", ctx2, "investigation")
        for j in range(4):
            add(f"tool{i}-{j}", f"{tool} on {project}: {['check the log','update the dashboard','schedule the review','resend the invitation'][j]}.","mail")
        add(f"person{i}",f"@{owner} will circulate the agenda before lunch.", "calendar")
        add(f"place{i}",f"{city} travel receipts were approved last week.", "operations")
    while len(rows) < n:
        i = len(rows)
        topic = rng.randrange(len(TOPICS))
        area, tool, _, _, _, _, _ = TOPICS[topic]
        info = dict(project=rng.choice(PROJECTS), area=area, room=rng.choice(ROOMS),
                    owner=f"eng{rng.randrange(220)}", ticket=rng.randrange(80000),
                    file=f"{tool}/run-{rng.randrange(300)}.log")
        note = rng.choice(TEMPLATES).format(**info)
        if i % 3 == 0:
            note += " " + rng.choice(OBS[topic]) + "."
        add(f"noise{i}",note,rng.choice(SOURCES),[area] if i%4==0 else [])
    rng.shuffle(rows)
    corpus = out / "corpus"
    corpus.mkdir(parents=True,exist_ok=True)
    with (corpus/"sessions.jsonl").open("w") as f:
        for row in rows:
            f.write(json.dumps(row) + "\n")
    counts = {}
    with (out/"queries.json").open("w") as f:
        queries = []
        for line in (HERE/"queries.tsv").read_text().splitlines():
            kind, q = line.split("\t")
            i = counts.get(kind, 0)
            query = dict(kind=kind, query=q, gold=key(f"{kind}{i}"))
            if kind == "graph":
                query["bridge"] = key(f"bridge{i}")
            queries.append(query)
            counts[kind] = i+1
        assert counts == {"exact":20,"concept":20,"graph":20}
        json.dump(queries,f)

if __name__ == "__main__":
    generate(int(sys.argv[1]),Path(sys.argv[2]))
