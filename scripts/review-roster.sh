#!/usr/bin/env bash
# Emit one argument per line for Lucidos's repository review policy.
set -euo pipefail
exec python3 - "$@" <<'PY'
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

ASTRA = "gpt-6.3-astra"
PREFERRED_MODELS = {"anthropic": ("claude-opus-5-6", "claude-opus-5-5"),
                    "openai": (ASTRA, "gpt-6.2-sol"),
                    "google": ("gemini-4-neon",)}
REPLACEMENT = "claude-code"
HARNESSES = ("pi", "claude-code", "copilot")
MISSING_SUBCOMMAND = re.compile(r"^error: (?:unrecognized|unknown) subcommand 'capabilities'\s*$", re.M)
MISSING_ENDPOINT = re.compile(
    r'^(?:lucidos: |Error: "?)GET \S+/api/v1/review/capabilities(?:\?\S*)? returned (?:404|405)\b',
    re.M,
)


def probe():
    result = subprocess.run(["lucidos", "review", "capabilities"], text=True, capture_output=True)
    if result.returncode == 0:
        return result.stdout
    if MISSING_SUBCOMMAND.search(result.stderr) or MISSING_ENDPOINT.search(result.stderr):
        print("review-roster: capabilities unavailable; using the legacy reviewer count", file=sys.stderr)
        return None
    raise ValueError(result.stderr.strip() or f"capabilities exited {result.returncode}")


def effort_for(model, target):
    efforts = model["efforts"]
    if model["model"] == ASTRA:
        return target if target in efforts else None
    preference = tuple(dict.fromkeys((target, "medium", "high", *sorted(efforts))))
    return next((value for value in preference if value in efforts and value not in {"xhigh", "max"}), None)


def hardest_families(report, model_families):
    scores = {}
    for review in report["verdicts"]:
        family = model_families.get((review["family"].replace("_", "-"), review["model"]))
        if family is None or review["round"] != report["round"]:
            continue
        verdict = review["verdict"]
        if verdict["status"] != "reviewed":
            continue
        counts = scores.setdefault(family, [0, 0])
        for finding in verdict["findings"]:
            if finding["category"] == "correctness":
                counts[0 if finding["severity"] == "blocking" else 1] += 1
    return scores


def roster(capabilities, opts):
    # The harness denotes how to run a model, not the model's family.
    by_family, model_families = {}, {}
    target = "high" if (opts.cycle, opts.scope) == ("harden", "full") else "medium"
    for harness in capabilities["harnesses"]:
        agent = harness["coding_agent"].replace("_", "-")
        if agent not in ((REPLACEMENT,) if opts.replacement else HARNESSES):
            continue
        for model in harness["models"]:
            name, family = model["model"], model["model_family"]
            model_families[agent, name] = family
            if not harness["installed_and_usable"] or harness["review_unavailable_reason"] is not None:
                continue
            effort = effort_for(model, target if family == "openai" else "medium")
            if effort:
                by_family.setdefault(family, []).append((agent, model, effort, harness["native_billing_is_plan"]))

    def best_slot(family):
        candidates = by_family[family]
        preferred = PREFERRED_MODELS.get(family, ())

        def rank(candidate):
            agent, model, effort, _ = candidate
            name = model["model"]
            return (HARNESSES.index(agent), preferred.index(name) if name in preferred else len(preferred),
                    name, effort)

        picked = min(candidates, key=rank)
        if family == "anthropic" and picked[0] == "pi" and picked[1]["route_is_plan"] is False:
            plan_claude = [candidate for candidate in candidates
                           if candidate[0] == "claude-code" and candidate[3] is True]
            if plan_claude:
                picked = min(plan_claude, key=rank)
        agent, model, effort, _ = picked
        slot = f"{agent}:{model['model']}:{effort}"
        if "\n" in slot or "\r" in slot:
            raise ValueError("a review slot must fit on one line")
        return slot

    families = [family for family in PREFERRED_MODELS if family in by_family]
    families.extend(sorted(by_family.keys() - PREFERRED_MODELS.keys()))
    if opts.scope == "delta" and opts.panel == 1:
        author = capabilities["author"] or {}
        families = [family for family in families if family != author.get("model_family")] or families
        if opts.round_one_report:
            scores = hardest_families(json.loads(opts.round_one_report.read_text()), model_families)
            families.sort(key=lambda family: scores.get(family, [0, 0]), reverse=True)
    if opts.replacement:
        if not families:
            raise ValueError("Claude Code cannot run reviews here, so the failed review has no replacement")
        return [best_slot(families[0])]
    if not families:
        raise ValueError("capabilities advertised no runnable review slots")
    return [best_slot(family) for family in families[:opts.panel]]


parser = argparse.ArgumentParser(description="Build Lucidos's review spawn arguments.")
parser.add_argument("--cycle", choices=("plan", "harden"), required=True)
parser.add_argument("--scope", choices=("full", "delta"), required=True)
size = parser.add_mutually_exclusive_group(required=True)
size.add_argument("--panel", type=int)
size.add_argument("--replacement", action="store_true",
                  help="print the one Claude Code slot that replaces a failed review")
parser.add_argument("--capabilities", type=Path, help="read offline capabilities JSON instead of probing Lucidos")
parser.add_argument("--round-one-report", type=Path, help="matched review-rounds report for the first panel")
opts = parser.parse_args()
if opts.panel is not None and opts.panel < 1:
    parser.error("--panel must be positive")
try:
    response = opts.capabilities.read_text() if opts.capabilities else probe()
    if response is None and opts.replacement:
        raise ValueError("this Lucidos cannot name a review slot, so the failed review has no replacement")
    if response is None:
        print("--reviewers", opts.panel, sep="\n")
    else:
        for slot in roster(json.loads(response), opts):
            print("--slot", slot, sep="\n")
except (OSError, TypeError, ValueError, KeyError, AttributeError) as error:
    print(f"review-roster: {error}", file=sys.stderr)
    sys.exit(1)
PY
