import argparse
import json
import sys

from controller import OperationError, config_path, resolve_source, snapshot


def projection(state):
    latest = state.last or {}
    current = state.red or state.running or latest
    repair = state.repair
    if state.red:
        verdict = "red"
    elif state.running:
        verdict = "running"
    else:
        verdict = {"Passed": "passed", "Abandoned": "unavailable"}.get(latest.get("verdict"), "idle")
    return {
        **current, "state": verdict, "queued": state.queued,
        "running": state.running, "red": state.red, "flaky": state.flaky,
        "repair": {"fix_thread_id": repair["fix_thread_id"],
                   "finding": repair} if repair else None,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    config = config_path()
    if not config.is_file():
        raise OperationError("The Factory main check trigger is missing its config.")
    source = resolve_source(json.loads(config.read_text()))
    status = projection(snapshot(source))
    if args.json:
        print(json.dumps(status))
        return
    print(f"Main check: {status['state']}.")
    for name in ("summary", "reason", "run_url"):
        if status.get(name):
            print(status[name])
    if status.get("to_sha"):
        print(f"Range: {status['from_sha']}..{status['to_sha']}")
    if status["repair"]:
        print(f"Repair thread: {status['repair']['fix_thread_id']}")
    for finding in status.get("failures", []):
        print(f"- {finding.get('suite', '')} {finding['name']}".strip())
    for gap in status.get("no_verdict", []):
        print(f"No verdict: {gap['shard'] or gap['phase']} ({gap['reason']})")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, OperationError) as exc:
        sys.exit(f"Factory main check: {exc}")
