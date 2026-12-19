import json
import os
import subprocess
import sys

from controller import (
    TRIGGER_SLUG, OperationError, command, config_path, load_config, resolve_source,
)


RUN_SCRIPT = "scripts/run.sh"
TRIGGER_RUN = {"type": "script", "path": f"triggers/{TRIGGER_SLUG}/{RUN_SCRIPT}"}


def local_coverage():
    triggers = json.loads(command("lucidos", "triggers", "list"))["triggers"]
    matches = [trigger for trigger in triggers if trigger.get("slug") == TRIGGER_SLUG]
    if len(matches) != 1:
        return False
    trigger = matches[0]
    if (trigger.get("standing_instruction") is not True or trigger.get("paused") is not False
            or not trigger.get("next_runs")
            or trigger.get("run") != TRIGGER_RUN):
        return False
    config_file = config_path()
    if not config_file.is_file():
        return False
    config = load_config(config_file)
    source = resolve_source(config)
    own_git = command("git", "rev-parse", "--path-format=absolute", "--git-common-dir")
    source_git = command("git", "-C", str(source), "rev-parse", "--path-format=absolute", "--git-common-dir")
    if own_git != source_git:
        return False
    run_script = config_file.parent / RUN_SCRIPT
    factory = source / "scripts/main-check-factory"
    github = factory / "github-ops.sh"
    controller_script = factory / "controller.py"
    if not all(path.is_file() for path in (run_script, github, controller_script)):
        return False
    controller_check = subprocess.run(
        [sys.executable, str(controller_script), "--config", str(config_file), "--check"],
        cwd=source, capture_output=True, timeout=20,
    )
    if controller_check.returncode != 0:
        return False
    preflight = subprocess.run(
        ["bash", str(github), "preflight", str(source)], cwd=source, capture_output=True, timeout=20,
        env={**os.environ, "GH_ACCOUNT_GITHUB_COM": config["github_account"]},
    )
    return preflight.returncode == 0


def coverage():
    try:
        if command("lucidos", "landing", "setting") == "another-host":
            return "another-host"
    except (OSError, OperationError):
        return "off"
    try:
        if local_coverage():
            return "here"
    except (OSError, ValueError, KeyError, OperationError, subprocess.TimeoutExpired):
        pass
    return "off"


if __name__ == "__main__":
    print(coverage())
