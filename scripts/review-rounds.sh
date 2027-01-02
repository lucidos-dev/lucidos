#!/usr/bin/env bash
# Decide what Lucidos's repository flow should do after a review panel settles.
set -euo pipefail
exec python3 - "$@" <<'PY'
import argparse
import hashlib
import json
from functools import lru_cache
from pathlib import Path
import re
import subprocess
import sys

EVENT = "ReviewVerdictRecorded"
REGION_RADIUS = 20
OUTCOMES = {"ResponseFailed": "failed", "ResponseCanceled": "stopped", "ResponseAborted": "aborted",
            "ResponseGenerated": "no-verdict", "SessionStarted": "running", "ContinuationRequested": "running",
            "MessageReceived": "running", "CodingAgentUserMessageSent": "running"}
POLICY_CODES = {"misalignment_policy_violation", "cyber_policy", "bio_policy"}


@lru_cache(maxsize=None)
def retained(commit, head):
    if not re.fullmatch(r'(?:[0-9a-f]{40}|[0-9a-f]{64})', commit or ''):
        return False
    return subprocess.run(['git', '--no-replace-objects', 'merge-base', '--is-ancestor', commit, head],
                          stderr=subprocess.DEVNULL, timeout=10).returncode == 0


def pending_ids(ids, ledger, head):
    pending = set(ids)
    if ledger and ledger.is_file():
        for line in ledger.read_text().splitlines():
            closed, _, event_id = line.partition(' ')
            if event_id in pending and retained(closed, head):
                pending.remove(event_id)
    return pending


def load_rosters(folder):
    rosters = [json.loads(path.read_text()) for path in folder.glob("[0-9]*.json")]
    rosters.sort(key=lambda item: item["round"])
    if not rosters or len({r["round"] for r in rosters}) != len(rosters):
        raise ValueError("expected one spawn response per round in this run")
    if len({(r["parent_thread_id"], r.get("cycle")) for r in rosters}) != 1:
        raise ValueError("the spawn responses do not belong to one parent and cycle")
    return rosters


def matched(events, expected):
    accepted = {}
    for row in sorted(events, key=lambda row: row.get("sequence", 0)):
        if row["event_type"] != EVENT:
            continue
        data = row["payload"]["data"]
        child = data["review_thread_id"]
        if child not in expected:
            continue
        roster, reviewer = expected[child]
        if not all(data.get(key) == roster.get(key) for key in
                   ("parent_thread_id", "cycle", "round", "base_sha", "head_sha")):
            continue
        if data["family"] != reviewer["coding_agent"] or data["verdict"]["status"] != "reviewed":
            continue
        accepted.setdefault(child, dict(data, event_id=row.get("id")))
    return accepted


def query(since, expected):
    command = ["lucidos", "events", "query", "--type", EVENT, "--since", since, "--limit", "200"]
    rows, cursor = [], []
    while True:
        page = json.loads(subprocess.check_output(command + cursor))
        rows.extend(page)
        if not page or len(matched(rows, expected)) == len(expected):
            return rows
        next_cursor = ["--before-event-id", page[-1]["id"]]
        if next_cursor == cursor:
            raise ValueError("verdict event pagination stopped advancing")
        cursor = next_cursor


def query_outcomes(children):
    rows = []
    for child in children:
        rows.extend(json.loads(subprocess.check_output(
            ["lucidos", "events", "query", "--thread-id", child, "--types", ",".join(OUTCOMES), "--limit", "20"])))
    return rows


def outcome_of(row):
    if row is None:
        return "running"
    outcome, payload = OUTCOMES[row["event_type"]], row["payload"]
    if outcome != "failed":
        return outcome
    error = (payload.get("error") or "").casefold()
    code = (payload.get("provider_error") or {}).get("code")
    if code in POLICY_CODES or any(words in error for words in ("policy", "safety system")):
        return "policy-block"
    return "sandbox" if "sandbox" in error else "failed"


def failures_of(reviewers, events):
    ends = {row["thread_id"]: row for row in sorted(events, key=lambda row: row.get("sequence", 0))
            if row["event_type"] in OUTCOMES}
    failures = []
    for reviewer in reviewers:
        row = ends.get(reviewer["thread_id"])
        failures.append(dict(thread_id=reviewer["thread_id"], family=reviewer["coding_agent"],
                             outcome=outcome_of(row), error=row["payload"].get("error") if row else None))
    return failures


def replaceable(failures):
    families = {failure["family"].replace("_", "-") for failure in failures}
    return ("pi" in families and "claude-code" not in families
            and all(failure["outcome"] == "failed" for failure in failures))


def covers(after, before):
    base, head = before["base_sha"], before["head_sha"]
    same_base = after["base_sha"] == base
    if after["head_sha"] == head:
        return same_base
    # A merge of main can move a harden base. The engine's coverage check judges that range.
    return retained(head, after["head_sha"]) and (
        same_base or (after.get("cycle") == "harden" and not retained(head, after["base_sha"])))


def check_replaced_ranges(rosters, replaced, reviewed):
    for index, before in enumerate(rosters):
        if before["round"] not in replaced:
            continue
        for after in rosters[index + 1:]:
            if not covers(after, before):
                raise ValueError(f"round {after['round']} does not cover "
                                 f"{before['base_sha']}...{before['head_sha']}, which has no verdict")
            if after["round"] in reviewed:
                break


def replacement_args(folder, rosters, replaced, current):
    latest = rosters[-1]
    number, base, head = latest["round"], latest["base_sha"], latest["head_sha"]
    if number not in replaced:
        raise ValueError(f"no replacement was decided for round {number}")
    if current != head:
        raise ValueError(f"the candidate moved, so review {base}...{current} as a new round instead")
    prompt = (folder / f"{number}.prompt.md").resolve()
    scope = (folder / f"{number}.scope").read_text().strip()
    if scope not in {"full", "delta"} or not prompt.read_text().strip():
        raise ValueError(f"round {number} has no usable saved scope and prompt")
    return ["--base", base, "--head", head, "--scope", scope, "--cycle", latest["cycle"], "--prompt-file", str(prompt)]


def key(finding):
    identity = [finding["file"], *[" ".join(finding[k].casefold().split()) for k in ("summary", "failure_scenario")]]
    return hashlib.sha256(json.dumps(identity).encode()).hexdigest()[:20]


def is_blocking(finding):
    return finding["category"] == "correctness" and finding["severity"] == "blocking"


def findings_for(verdicts):
    return [dict(finding, id=key(finding), round=r["round"], review_thread_id=r["review_thread_id"])
            for r in verdicts.values() for finding in r["verdict"]["findings"]]


def read_json(path, default):
    return json.loads(path.read_text()) if path.exists() else default


def load_resolutions(path):
    resolutions = read_json(path, {})
    for finding_id, disposition in resolutions.items():
        status, reason = disposition.get("status"), disposition.get("reason")
        if (status not in {"fixed", "rejected", "edge"}
                or not isinstance(reason, str) or not reason.strip()):
            raise ValueError(f"finding {finding_id} needs a fixed, rejected, or edge disposition with a reason")
        if status in {"fixed", "edge"} and type(disposition.get("round")) is not int:
            raise ValueError(f"finding {finding_id} needs an integer evidence round")
    return resolutions


def load_rounds(path, rosters):
    rounds = read_json(path, [])
    known = {roster["round"] for roster in rosters}
    if not isinstance(rounds, list) or any(type(n) is not int or n not in known for n in rounds):
        raise ValueError(f"{path.name} must list recorded round numbers from this run")
    return rounds


def record_round(path, rounds, rosters, round_num):
    if round_num not in {roster["round"] for roster in rosters}:
        raise ValueError(f"cannot record round {round_num} in {path.name}: no saved roster")
    pending = path.with_suffix(".tmp")
    pending.write_text(json.dumps(sorted(set(rounds) | {round_num})) + "\n")
    pending.replace(path)


def open_finding(finding, resolution):
    return resolution is None or (
        resolution["status"] in {"fixed", "edge"} and finding["round"] > resolution["round"]
    )


def ping_pong(latest, past):
    for finding in sorted(latest, key=lambda f: (f["file"], f["line"])):
        nearby = [f for f in past if f["file"] == finding["file"]
                  and abs(f["line"] - finding["line"]) <= REGION_RADIUS]
        if len({f["round"] for f in nearby}) >= 2:
            lines = [finding["line"], *[f["line"] for f in nearby]]
            return f"{finding['file']}:{max(1, min(lines))}-{max(lines)}"
    return None


def decide(rosters, verdicts, resolutions, rework_boundary, cap, failures):
    latest = rosters[-1]
    round_num = latest["round"]
    all_findings = findings_for(verdicts)
    unresolved, downgraded, fixed = {}, {}, []
    for finding in sorted(filter(is_blocking, all_findings), key=lambda f: f["round"]):
        finding_id = finding["id"]
        disposition = resolutions.get(finding_id)
        if open_finding(finding, disposition):
            downgraded.pop(finding_id, None)
            unresolved[finding_id] = finding
        elif disposition["status"] == "edge":
            downgraded[finding_id] = dict(finding, reason=disposition["reason"])
        elif disposition["status"] == "fixed" and rework_boundary < finding["round"] < round_num:
            fixed.append(finding)
    current = [f for f in unresolved.values() if f["round"] == round_num]
    missing = [r["thread_id"] for r in latest["spawned"] if r["thread_id"] not in verdicts]
    report = dict(parent_thread_id=latest["parent_thread_id"], base_sha=latest["base_sha"],
                  head_sha=latest["head_sha"], cycle=latest.get("cycle"), round=round_num, rounds=len(rosters), cap=cap,
                  missing=missing, failures=failures, unresolved=list(unresolved.values()), downgraded=list(downgraded.values()),
                  nonblocking=[f for f in all_findings if not is_blocking(f)],
                  verdicts=list(verdicts.values()))
    region = None
    error = None
    if not any(r["round"] == round_num for r in verdicts.values()):
        if replaceable(failures) and len(rosters) < cap:
            decision = "replace"
        else:
            causes = ", ".join(f"{f['family']} {f['outcome']}" for f in failures)
            decision, error = None, f"no validated verdict from the latest panel ({causes})"
    elif not unresolved:
        decision = "done"
    elif len(rosters) >= cap:
        decision = "escalate"
    elif not current:
        decision, error = None, "unsettled earlier findings need a disposition before this round can close"
    elif (region := ping_pong(current, fixed)) is not None:
        decision = "rework"
    else:
        decision = "continue"
    return dict(report, decision=decision, region=region, error=error)


parser = argparse.ArgumentParser(description="Decide the next repository review step.")
shared = argparse.ArgumentParser(add_help=False)
shared.add_argument("--spawns", type=Path, required=True, help="folder with numbered spawn replies")
commands = parser.add_subparsers(dest="action", required=True)
commands.add_parser("record-rework", parents=[shared]).add_argument("--round", type=int, required=True)
replay = commands.add_parser("replacement-args", parents=[shared],
                             help="print the failed round's exact spawn arguments, one per line")
replay.add_argument("--head", required=True, help="full commit ID of the current candidate")
evidence = argparse.ArgumentParser(add_help=False, parents=[shared])
source = evidence.add_mutually_exclusive_group(required=True)
source.add_argument("--since", help="ISO timestamp before the first spawn in this run")
source.add_argument("--since-file", type=Path, help="saved timestamp for live verdicts")
source.add_argument("--events", type=Path, help="offline event fixture; does not publish a decision event")
command = commands.add_parser("decide", parents=[evidence])
command.add_argument("--cap", type=int, required=True)
command.add_argument("--report", type=Path, required=True)
triage = commands.add_parser("check-triage", parents=[evidence])
triage.add_argument("--event-ids", nargs="+", required=True)
triage.add_argument("--completed", type=Path)
triage.add_argument("--head", required=True)
opts = parser.parse_args()
try:
    if opts.action == "check-triage":
        pending = pending_ids(opts.event_ids, opts.completed, opts.head)
        if not pending:
            sys.exit(0)
    rosters = load_rosters(opts.spawns)
    reworks_path = opts.spawns / "reworks.json"
    reworks = load_rounds(reworks_path, rosters)
    replacements_path = opts.spawns / "replacements.json"
    replacements = load_rounds(replacements_path, rosters)
    if opts.action == "record-rework":
        record_round(reworks_path, reworks, rosters, opts.round)
        sys.exit(0)
    if opts.action == "replacement-args":
        print(*replacement_args(opts.spawns, rosters, replacements, opts.head), sep="\n")
        sys.exit(0)
    if opts.action == "decide" and opts.cap < 1:
        raise ValueError("cap must be positive")
    resolutions = load_resolutions(opts.spawns / "resolutions.json")
    if opts.since_file:
        opts.since = opts.since_file.read_text().strip()
    if rosters[-1].get('cycle') == 'harden':
        head = opts.head if opts.action == 'check-triage' else rosters[-1]['head_sha']
        for disposition in resolutions.values():
            if disposition['status'] == 'fixed' and not retained(disposition.get('fixed_sha'), head):
                raise ValueError('the review target must contain each fixed_sha from the harden dispositions')
    expected = {reviewer["thread_id"]: (roster, reviewer) for roster in rosters for reviewer in roster["spawned"]}
    events = json.loads(opts.events.read_text()) if opts.events else query(opts.since, expected)
    verdicts = matched(events, expected)
    if opts.action == "check-triage":
        if pending - {v["event_id"] for v in verdicts.values()}:
            raise ValueError("missing roster for a coverage verdict")
        for finding in filter(is_blocking, findings_for(verdicts)):
            if open_finding(finding, resolutions.get(finding["id"])):
                raise ValueError("review findings still need triage")
        sys.exit(0)
    check_replaced_ranges(rosters, replacements, {v["round"] for v in verdicts.values()})
    absent = [r for r in rosters[-1]["spawned"] if r["thread_id"] not in verdicts]
    outcomes = events if opts.events else query_outcomes([r["thread_id"] for r in absent])
    result = decide(rosters, verdicts, resolutions, max(reworks, default=0), opts.cap, failures_of(absent, outcomes))
    opts.report.write_text(json.dumps(result, indent=2) + "\n")
    if result["error"]:
        raise ValueError(result["error"])
    decision = result["decision"]
    if decision == "replace":
        record_round(replacements_path, replacements, rosters, result["round"])
    output = f"{decision} {result['region']}" if result["region"] else decision
    if not opts.events:
        if decision == "done" and result['cycle'] == 'harden':
            ids = [v["event_id"] for v in verdicts.values() if v["event_id"]]
            closed = result['head_sha']
            (opts.spawns.parent / "triaged").write_text("".join(f"{closed} {event_id}\n" for event_id in ids))
        payload = {k: result[k] for k in ("parent_thread_id", "head_sha", "cycle", "round", "rounds", "cap", "decision", "region")}
        payload["unresolved"] = [f["id"] for f in result["unresolved"]]
        try:
            subprocess.run(["lucidos", "events", "emit", "ReviewRoundDecided", "--summary", f"Review round: {output}",
                            "--payload", json.dumps(payload)], stdout=subprocess.DEVNULL, check=True)
        except (OSError, subprocess.CalledProcessError) as error:
            print(f"review-rounds: could not emit ReviewRoundDecided: {error}", file=sys.stderr)
    print(output)
except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError) as error:
    print(f"review-rounds: {error}", file=sys.stderr)
    sys.exit(1)
PY
