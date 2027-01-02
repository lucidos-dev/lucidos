#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHONDONTWRITEBYTECODE=1 python3 - "$SCRIPT_DIR/../review-rounds.sh" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

rounds_script = Path(sys.argv[1]).resolve()
scratch = rounds_script.parents[1] / ".lucidos"
scratch.mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=scratch) as temp:
    root = Path(temp)
    events, report = root / "events.json", root / "report.json"
    rosters = root / "spawns"
    rosters.mkdir()

    def finding(name, *, line=20, severity="blocking", category="correctness", file="src/recovery.rs"):
        return dict(file=file, line=line, summary=name, failure_scenario=f"{name} breaks a normal run",
                    category=category, severity=severity)

    def round_data(n, findings, *, valid=True):
        ident = dict(parent_thread_id="parent", cycle="anything", round=n, base_sha="base", head_sha=f"head-{n}")
        child = f"review-thread-{n}"
        row = dict(**ident, spawned=[dict(thread_id=child, coding_agent="pi", model="review-model")], unavailable=[])
        (rosters / f"{n}.json").write_text(json.dumps(row))
        return dict(event_type="ReviewVerdictRecorded", payload=dict(type="ReviewVerdictRecorded", data=dict(
            **ident, review_thread_id=child, family="pi", model="review-model",
            verdict=dict(status="reviewed" if valid else "unable", findings=findings))))

    def decide(payload, cap=8):
        events.write_text(json.dumps(payload))
        result = subprocess.run([rounds_script, "decide", "--spawns", rosters, "--cap", str(cap),
                                 "--events", events, "--report", report], check=False, text=True, capture_output=True)
        return result.returncode, result.stdout.strip(), json.loads(report.read_text())

    def record_rework(n, *, check=True):
        return subprocess.run([rounds_script, "record-rework", "--spawns", rosters, "--round", str(n)],
                              check=check, text=True, capture_output=True)

    first = round_data(1, [finding("Guard takes the wrong branch")])
    status, verdict, body = decide([first])
    assert (status, verdict) == (0, "continue"), (status, verdict, body)
    assert len(body["unresolved"]) == 1

    def triaged(*ids):
        return subprocess.run([rounds_script, "check-triage", "--spawns", rosters, "--events", events,
                               "--head", "head-1", "--event-ids", *ids], capture_output=True).returncode == 0

    roster = rosters / "1.json"
    row = json.loads(roster.read_text())
    row["spawned"].append(dict(thread_id="peer", coding_agent="pi"))
    roster.write_text(json.dumps(row))
    first["id"] = "blocked"
    peer = json.loads(json.dumps(first))
    peer["id"] = "clean"
    peer["payload"]["data"]["review_thread_id"] = "peer"
    peer["payload"]["data"]["verdict"]["findings"] = []
    events.write_text(json.dumps([first, peer]))
    assert not triaged("clean"), "one clean proof link must not hide a peer blocker"
    dispositions = rosters / "resolutions.json"
    dispositions.write_text(json.dumps({body["unresolved"][0]["id"]: dict(status="fixed", round=1, reason="Fixed")}))
    assert triaged("clean") and triaged("blocked")
    assert not triaged("unrelated")
    dispositions.unlink()
    assert not triaged("blocked")

    edge = round_data(1, [finding("Narrow timing", severity="edge"), finding("Length", category="cleanup")])
    assert decide([edge])[:2] == (0, "done")
    assert decide([edge])[2]["nonblocking"][0]["severity"] == "edge"

    invalid = round_data(1, [], valid=False)
    status, verdict, data = decide([invalid])
    assert status != 0 and not verdict and data["missing"] == ["review-thread-1"]

    first = round_data(1, [finding("Guard takes the wrong branch")])
    second = round_data(2, [finding("Promise settled twice", line=28)])
    third = round_data(3, [finding("Settler drops delayed work", line=35)])
    status, verdict, data = decide([first, second, third], cap=3)
    assert (status, verdict) == (0, "escalate") and len(data["unresolved"]) == 3
    resolutions = rosters / "resolutions.json"
    prior = {f["id"]: dict(status="rejected", round=f["round"], reason="Reproduced the expected behavior")
             for f in data["unresolved"] if f["round"] < 3}
    resolutions.write_text(json.dumps(prior))
    assert decide([third, second, first])[:2] == (0, "continue")
    for disposition in prior.values():
        disposition.update(status="fixed", reason="Verified the fix")
    resolutions.write_text(json.dumps(prior))
    assert decide([third, second, first])[:2] == (0, "rework src/recovery.rs:20-35")

    nearby_foreign = json.loads(json.dumps(third))
    nearby_foreign["payload"]["data"]["cycle"] = "other"
    assert decide([first, second, nearby_foreign])[0] != 0
    unrelated = round_data(3, [finding("Other problem", file="src/model.rs")])
    assert decide([first, second, unrelated])[:2] == (0, "continue")

    fourth = round_data(4, [finding("Guard takes the wrong branch")])
    status, verdict, body = decide([first, second, third, fourth])
    assert (status, verdict) == (0, "rework src/recovery.rs:20-28")
    assert any(f["round"] == 4 for f in body["unresolved"])
    fourth = round_data(4, [])
    body = decide([first, second, third, fourth])[2]
    prior.update({f["id"]: dict(status="fixed", round=3, reason="Verified against the whole region")
                  for f in body["unresolved"]})
    resolutions.write_text(json.dumps(prior))
    assert decide([first, second, third, fourth])[:2] == (0, "done")

    # The rewrite resets detection, not the cap or earlier dispositions.
    record_rework(3)
    record_rework(3)
    assert json.loads((rosters / "reworks.json").read_text()) == [3]
    assert record_rework(8, check=False).returncode != 0
    fourth = round_data(4, [finding("New guard fails", line=24)])
    status, verdict, body = decide([first, second, third, fourth])
    assert (status, verdict, body["rounds"]) == (0, "continue", 4)
    assert [f["summary"] for f in body["unresolved"]] == ["New guard fails"]
    prior.update({f["id"]: dict(status="fixed", round=4, reason="Fixed again") for f in body["unresolved"]})
    resolutions.write_text(json.dumps(prior))
    fifth = round_data(5, [finding("New state missing", line=25)])
    history = [first, second, third, fourth, fifth]
    assert decide(history)[:2] == (0, "continue")
    status, verdict, body = decide(history, cap=5)
    assert (status, verdict) == (0, "escalate")
    open_id = body["unresolved"][0]["id"]
    for invalid_status, reason in [("edge", "  "), ("maybe", "Not actionable")]:
        prior[open_id] = dict(status=invalid_status, round=5, reason=reason)
        resolutions.write_text(json.dumps(prior))
        assert decide(history, cap=5)[0] != 0
    reason = "Only possible for an unsupported input"
    prior[open_id] = dict(status="edge", round=5, reason=reason)
    resolutions.write_text(json.dumps(prior))
    status, verdict, revised = decide(history, cap=5)
    assert (status, verdict, revised["head_sha"]) == (0, "done", body["head_sha"])
    assert not revised["unresolved"]
    assert [(f["id"], f["reason"]) for f in revised["downgraded"]] == [(open_id, reason)]
    reopened = round_data(6, [finding("New state missing", line=25)])
    status, verdict, rerun = decide([*history, reopened])
    assert (status, verdict) == (0, "continue"), (status, verdict, rerun)
    assert [(f["id"], f["round"]) for f in rerun["unresolved"]] == [(open_id, 6)]
    assert not rerun["downgraded"]
    prior[open_id] = dict(status="edge", reason=reason)
    resolutions.write_text(json.dumps(prior))
    assert decide(history, cap=5)[0] != 0
    prior[open_id] = dict(status="fixed", round=5, reason="Fixed after review")
    resolutions.write_text(json.dumps(prior))
    sixth = round_data(6, [finding("New state duplicates work", line=26)])
    assert decide([*history, sixth])[:2] == (0, "rework src/recovery.rs:24-26")

    # A lone failed reviewer is replaced once, on the failed round's exact range.
    repo = root / "repo"
    repo.mkdir()

    def git(*args):
        return subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", *args],
                              cwd=repo, check=True, text=True, capture_output=True).stdout.strip()

    git("init", "-q")
    git("config", "commit.gpgsign", "false")
    shas = []
    for n in range(4):
        git("commit", "-q", "--allow-empty", "-m", f"commit {n}")
        shas.append(git("rev-parse", "HEAD"))
    start, failed, moved = shas[0], shas[2], shas[3]
    spawns = root / "replace" / "spawns"
    spawns.mkdir(parents=True)

    def run(*args):
        return subprocess.run([rounds_script, *args], cwd=repo, text=True, capture_output=True)

    def panel(n, agents, *, base=start, head=failed, cycle="plan"):
        ident = dict(parent_thread_id="parent", cycle=cycle, round=n, base_sha=base, head_sha=head)
        row = dict(**ident, unavailable=[],
                   spawned=[dict(thread_id=f"{agent}-{n}", coding_agent=agent, model="m") for agent in agents])
        (spawns / f"{n}.json").write_text(json.dumps(row))
        return {agent: dict(event_type="ReviewVerdictRecorded", payload=dict(data=dict(
            **ident, review_thread_id=f"{agent}-{n}", family=agent, model="m",
            verdict=dict(status="reviewed", findings=[])))) for agent in agents}

    def ended(child, kind="ResponseFailed", sequence=2, **payload):
        return dict(event_type=kind, thread_id=child, sequence=sequence, payload=payload)

    def settle(*rows, cap=8):
        events.write_text(json.dumps(rows))
        result = run("decide", "--spawns", spawns, "--cap", str(cap), "--events", events, "--report", report)
        return result.returncode, result.stdout.strip(), json.loads(report.read_text()), result.stderr

    blocked = dict(error="Request blocked.")
    replacements = spawns / "replacements.json"
    verdicts = panel(1, ["claude-code", "pi"])
    assert settle(verdicts["claude-code"], ended("pi-1", **blocked))[:2] == (0, "done")
    assert not replacements.exists()
    status, verdict, data, _ = settle(ended("claude-code-1", error="Overloaded"), ended("pi-1", **blocked))
    assert status != 0 and not verdict, "Claude Code already had its turn on this panel"
    assert [f["outcome"] for f in data["failures"]] == ["failed", "failed"]

    panel(1, ["pi", "copilot"])
    assert settle(ended("pi-1", **blocked), ended("copilot-1", "SessionStarted"))[0] != 0
    assert settle(ended("pi-1", **blocked))[0] != 0, "an unknown peer may still be running"
    assert settle(ended("pi-1", **blocked), ended("copilot-1", "ResponseCanceled", cause="user_stop"))[0] != 0
    assert settle(ended("pi-1", **blocked), ended("copilot-1", error="Overloaded"))[:2] == (0, "replace")
    replacements.unlink()
    panel(1, ["copilot"])
    assert settle(ended("copilot-1", error="Overloaded"))[0] != 0

    panel(1, ["pi"])
    for outcome, row in [
        ("stopped", ended("pi-1", "ResponseCanceled", cause="user_stop")),
        ("aborted", ended("pi-1", "ResponseAborted", cause="engine_shutdown")),
        ("no-verdict", ended("pi-1", "ResponseGenerated", text="Pi review unavailable on this host: no sandbox")),
        ("sandbox", ended("pi-1", error="Failed to start the coding agent: The sandbox could not enter a mount namespace.")),
        ("policy-block", ended("pi-1", error="Invalid prompt: your prompt was flagged as potentially violating our usage policy.")),
        ("policy-block", ended("pi-1", error="This request was blocked by our safety systems. Reason: Potentially unintended activity.")),
        ("policy-block", ended("pi-1", error="Stopped.",provider_error=dict(code="cyber_policy"))),
    ]:
        status, verdict, data, stderr = settle(row)
        assert status != 0 and not verdict, (outcome, verdict)
        assert data["failures"][0]["outcome"] == outcome, data["failures"]
        assert outcome in stderr, stderr
    for turn in ("SessionStarted", "ContinuationRequested", "MessageReceived", "CodingAgentUserMessageSent"):
        assert settle(ended("pi-1", **blocked), ended("pi-1", turn, 3))[0] != 0, f"{turn} makes the review live"
    assert settle(ended("pi-1", **blocked), cap=1)[0] != 0
    assert not replacements.exists()

    def replay(head=failed):
        return run("replacement-args", "--spawns", spawns, "--head", head)

    assert replay().returncode != 0, "nothing decided on a replacement yet"
    status, verdict, data, _ = settle(ended("pi-1", "SessionStarted", 1), ended("pi-1", **blocked))
    assert (status, verdict, data["base_sha"], data["head_sha"]) == (0, "replace", start, failed)
    assert data["failures"] == [dict(thread_id="pi-1", family="pi", outcome="failed", error="Request blocked.")]
    assert json.loads(replacements.read_text()) == [1]

    working, saved = root / "prompt.md", spawns / "1.prompt.md"
    working.write_text("Delta review.\nRewritten region: `src/a.rs:1-9`.\n")
    assert replay().returncode != 0
    (spawns / "1.scope").write_text("delta\n")
    assert replay().returncode != 0
    saved.write_bytes(working.read_bytes())
    original = saved.read_bytes()
    working.write_text("Another round")
    result = replay()
    assert result.returncode == 0, result.stderr
    args = result.stdout.splitlines()
    assert args == ["--base", start, "--head", failed, "--scope", "delta", "--cycle", "plan",
                    "--prompt-file", str(saved)], args
    assert Path(args[-1]).read_bytes() == original
    result = replay(moved)
    assert result.returncode != 0 and not result.stdout and f"{start}...{moved}" in result.stderr, result

    clean = panel(2, ["claude-code"])
    assert settle(clean["claude-code"])[:2] == (0, "done")
    assert settle(ended("claude-code-2", error="Overloaded"))[0] != 0, "a replacement is never replaced"
    assert json.loads(replacements.read_text()) == [1]
    for base, head, allowed in [(shas[1], failed, False), (start, moved, True), (failed, moved, False),
                                (shas[1], moved, False), (start, shas[1], False)]:
        clean = panel(2, ["pi"], base=base, head=head)
        status, verdict, _, stderr = settle(clean["pi"])
        assert (status == 0, verdict) == (allowed, "done" if allowed else ""), (base, head, stderr)

    first = panel(2, ["claude-code"])
    for base, allowed in [(failed, False), (start, True)]:
        clean = panel(3, ["pi"], base=base, head=moved)
        assert (settle(clean["pi"])[1] == "done") == allowed, "a failed replacement leaves the range open"
    clean = panel(3, ["pi"], base=failed, head=moved)
    assert settle(first["claude-code"], clean["pi"])[1] == "done", "a verdict closes the range"
    (spawns / "3.json").unlink()

    panel(1, ["pi"], cycle="harden")
    for base, allowed in [(shas[1], True), (failed, False)]:
        clean = panel(2, ["pi"], base=base, head=moved, cycle="harden")
        assert (settle(clean["pi"])[1] == "done") == allowed, base

    # A failing telemetry emit warns on stderr without discarding a valid decision.
    bin_dir = root / "bin"
    bin_dir.mkdir()
    sixth = round_data(6, [])
    events.write_text(json.dumps([*history, sixth]))
    stub = bin_dir / "lucidos"
    stub.write_text(f"#!/usr/bin/env bash\nif [ \"$1 $2\" = \"events query\" ]; then cat \"{events}\"; exit 0; fi\nexit 1\n")
    stub.chmod(0o755)
    env = dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}")
    emitted = subprocess.run([rounds_script, "decide", "--spawns", rosters, "--cap", "8",
                              "--since", "2026-12-13T00:00:00Z", "--report", report],
                             env=env, text=True, capture_output=True)
    assert (emitted.returncode, emitted.stdout.strip()) == (0, "done"), (emitted.returncode, emitted.stdout, emitted.stderr)
    assert "could not emit ReviewRoundDecided" in emitted.stderr, emitted.stderr
    print("review rounds: blocking, edge, missing, isolation, rework reset, resolution, escalation, and replacement")
PY
