import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

from controller import (
    TRIGGER_SLUG, OperationError, command, config_path, load_config, resolve_source,
)


RUN_SCRIPT = "scripts/run.sh"
TRIGGER_RUN = {"type": "script", "path": f"triggers/{TRIGGER_SLUG}/{RUN_SCRIPT}"}
COVERAGE_REASONS = json.loads(Path(__file__).with_name("coverage-reasons.json").read_text())


def local_coverage_reason():
    triggers = json.loads(command("lucidos", "triggers", "list"))["triggers"]
    matches = [trigger for trigger in triggers if trigger.get("slug") == TRIGGER_SLUG]
    if len(matches) != 1:
        return "trigger-missing"
    trigger = matches[0]
    if trigger.get("standing_instruction") is not True:
        return "trigger-not-authorized"
    if trigger.get("paused") is not False:
        return "trigger-paused"
    next_runs = trigger.get("next_runs")
    if not isinstance(next_runs, list) or not next_runs:
        return "trigger-unscheduled"
    if trigger.get("run") != TRIGGER_RUN:
        return "trigger-run-mismatch"
    try:
        config_file = config_path()
    except OperationError:
        return "config-missing"
    if not config_file.is_file():
        return "config-missing"
    try:
        config = load_config(config_file)
        if not isinstance(config.get("repository"), str) or not config["repository"].strip():
            return "config-invalid"
    except (OSError, ValueError, AttributeError, OperationError):
        return "config-invalid"
    try:
        source = resolve_source(config)
        own_git = command("git", "rev-parse", "--path-format=absolute", "--git-common-dir")
        source_git = command("git", "-C", str(source), "rev-parse", "--path-format=absolute", "--git-common-dir")
    except OperationError:
        return "checkout-mismatch"
    if not own_git or own_git != source_git:
        return "checkout-mismatch"
    run_script = config_file.parent / RUN_SCRIPT
    factory = source / "scripts/main-check-factory"
    github = factory / "github-ops.sh"
    controller_script = factory / "controller.py"
    if not all(path.is_file() for path in (run_script, github, controller_script)):
        return "scripts-missing"
    controller_check = subprocess.run(
        [sys.executable, str(controller_script), "--config", str(config_file), "--check"],
        cwd=source, capture_output=True, timeout=20,
    )
    if controller_check.returncode != 0:
        return "controller-check-failed"
    preflight = subprocess.run(
        ["bash", str(github), "preflight", str(source)], cwd=source, capture_output=True, timeout=20,
        env={**os.environ, "GH_ACCOUNT_GITHUB_COM": config["github_account"]},
    )
    if preflight.returncode == 0:
        return "verified" if preflight.stdout == b"verified\n" else "probe-error"
    first_line, _, _ = preflight.stderr.partition(b"\n")
    reason = first_line.decode("ascii", errors="replace").removeprefix("reason: ")
    if first_line.startswith(b"reason: ") and COVERAGE_REASONS.get(reason) == "off":
        return reason
    return "probe-error"


def coverage_reason():
    try:
        setting = command("lucidos", "landing", "setting")
    except (OSError, ValueError, OperationError):
        return "landing-setting-unreadable"
    if setting == "another-host":
        return "landing-another-host"
    if setting != "here":
        return "landing-setting-unreadable"
    return local_coverage_reason()


def coverage():
    try:
        reason = coverage_reason()
    except subprocess.TimeoutExpired:
        reason = "probe-timeout"
    except Exception:
        reason = "probe-error"
    return COVERAGE_REASONS[reason], reason


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    mode, reason = coverage()
    print(json.dumps({"mode": mode, "reason": reason}) if args.json else mode)


if __name__ == "__main__":
    main()
