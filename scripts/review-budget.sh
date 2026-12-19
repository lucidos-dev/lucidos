#!/usr/bin/env bash
# Compute Lucidos's repository review budget for a range or a plan.
# Prints JSON. A live thread also records ReviewBudgetComputed.
set -euo pipefail
exec python3 - "$@" <<'PY'
import argparse
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys

# A logic class may be declared under a plan's Logic Types heading, or inferred
# from a path or a changed hunk. Match inflections and compound identifiers.
LOGIC = {
    "realtime-media": (9, r"\b(?:audio|voice|realtime[_ -]?media|sample[_ -]?rate|vad|jitter[_ -]?buffer)"),
    "security": (8, r"\b(?:security|permission|credential|sandbox|trusted|authenticat|authoriz|untrusted|signature|landlock|seatbelt)"),
    "transactions": (8, r"\b(?:migrations?|transaction|commit_transaction|rollback|ALTER TABLE|FOR UPDATE)\b"),
    "concurrency": (8, r"\b(?:concurrency|race condition|semaphore|mutex|rwlock|select!|task[_ -]?queue|async lifecycle)"),
    "state-recovery": (7, r"\b(?:state[_ -]?machine|recover(?:y|ed)|lifecycle|idempotent|state[_ -]?transition|replay)"),
    "platform": (6, r"\b(?:platform|device[_ -]?api|avfoundation|webkit|apns|windows|linux|macos|darwin)"),
    "contracts": (4, r"\b(?:contracts?|schemas?|serde|payload|wire[_ -]?format|serializ)"),
    "code": (3, r"\b(?:fn|function|async|impl|struct|trait|class|enum)\b"),
}
# Calibrated against the historical max-round histogram by initial panel.
BANDS = ((3, 1, 3), (8, 2, 6), (math.inf, 3, 8))
CODE = {".rs", ".ts", ".tsx", ".js", ".jsx", ".sql"}


def git(*args):
    return subprocess.check_output(["git", *args])


def frozen(ref):
    return git("rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}").decode().strip()


def generated(path):
    parts = PurePosixPath(path).parts
    return any(p in {"generated", "__snapshots__"} for p in parts) or path.endswith((".lock", "-lock.json", ".snap"))


def fixture(path):
    parts = PurePosixPath(path).parts
    return any(p in {"tests", "__tests__", "fixtures", "e2e"} for p in parts) or bool(
        re.search(r"(?:[._-](?:spec|test|tests)|_test)\.[^.]+$", path)
    )


def components(paths):
    return {
        "/".join(PurePosixPath(path).parts[:2]) if path.startswith(("crates/", "packages/"))
        else PurePosixPath(path).parts[0]
        for path in paths
    }


def measure_change(base, head):
    rev = f"{frozen(base)}...{frozen(head)}"
    options = ["--no-ext-diff", "--no-textconv", "--no-renames"]
    stats = git("diff", *options, "--numstat", "-z", rev, "--")
    lines, paths = 0, []
    for row in stats.split(b"\0"):
        if not row:
            continue
        added, deleted, name = row.split(b"\t", 2)
        path = os.fsdecode(name)
        if generated(path):
            continue
        paths.append(path)
        lines += sum(int(n) for n in (added, deleted) if n != b"-")

    production = [p for p in paths if not fixture(p) and PurePosixPath(p).suffix not in {".md", ".txt"}]
    supported = [p for p in production if PurePosixPath(p).suffix in CODE]
    material = "\n".join(production).replace("_", " ").replace("/", " ")
    if supported:
        patch = git("--literal-pathspecs", "diff", *options, "-U0", rev, "--", *supported)
        material += "\n" + "\n".join(line[1:] for line in patch.decode(errors="replace").splitlines()
                                     if line.startswith("+") and not line.startswith("+++"))
    return lines, paths, material, rev


def measure_plan(name):
    content = Path(name).read_text()
    # Paths show planned spread. The declaration states kinds a text scan could miss.
    paths = sorted(set(re.findall(r"(?:crates|packages|scripts|system-knowhow|docs|\.agents)/[\w./-]+", content)))
    declared = re.search(r"(?im)^#{2,6} +Logic Types\s*\n([\s\S]*?)(?=^#{1,6} |\Z)", content)
    material = (declared.group(1) if declared else "") + "\n" + "\n".join(paths).replace("_", " ").replace("/", " ")
    if not declared:
        material += "\n" + content
    return len(content.splitlines()), paths, material, name


def compute(kind, args):
    lines, paths, material, target = measure_change(*args) if kind == "change" else measure_plan(*args)
    logic = sorted((name for name, (_, pattern) in LOGIC.items() if re.search(pattern, material, re.I)),
                   key=lambda name: (-LOGIC[name][0], name))
    if kind == "plan" and "code" not in logic:
        logic.append("code")
    spread = sorted(components(paths))
    logic_score = (LOGIC[logic[0]][0] + 0.6 * min(len(logic) - 1, 3)) if logic else 0
    spread_score = min(4, 1.4 * math.log2(max(1, len(spread))))
    size_score = min(2.5, math.log2(1 + lines / 40) / 3)
    score = round(logic_score + spread_score + size_score, 4)
    _, panel, cap = next(band for band in BANDS if score < band[0])
    return dict(kind=kind, target=target, score=score, panel=panel, cap=cap, logic=logic, spread=spread, lines=lines)


parser = argparse.ArgumentParser(description="Size Lucidos's review panel and backstop.")
subcommands = parser.add_subparsers(dest="kind", required=True)
for name, args in [("change", ("base", "head")), ("plan", ("path",))]:
    command = subcommands.add_parser(name)
    for arg in args:
        command.add_argument(arg)
    command.add_argument("--no-emit", action="store_true")
opts = parser.parse_args()
inputs = [opts.base, opts.head] if opts.kind == "change" else [opts.path]
try:
    result = compute(opts.kind, inputs)
    if not opts.no_emit and (thread := os.environ.get("LUCIDOS_THREAD_ID")):
        payload = dict(result, thread_id=thread)
        try:
            subprocess.run(["lucidos", "events", "emit", "ReviewBudgetComputed", "--summary",
                            f"Review budget: {result['panel']} reviewers, cap {result['cap']}",
                            "--payload", json.dumps(payload)], stdout=subprocess.DEVNULL, check=True)
        except (OSError, subprocess.CalledProcessError) as error:
            print(f"review-budget: could not emit ReviewBudgetComputed: {error}", file=sys.stderr)
    print(json.dumps(result, sort_keys=True))
except (OSError, ValueError, subprocess.CalledProcessError) as error:
    print(f"review-budget: {error}", file=sys.stderr)
    sys.exit(1)
PY
