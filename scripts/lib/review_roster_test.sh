#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
python3 - "$SCRIPT_DIR/../review-roster.sh" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

script = Path(sys.argv[1]).resolve()
scratch = script.parents[1] / ".lucidos"
scratch.mkdir(exist_ok=True)


def model(name, family, *, plan=False, efforts=("medium", "high"), provider=None):
    return dict(model=name, model_family=family, efforts=list(efforts),
                route_provider=provider or family, route_is_plan=plan)


def harness(name, *models, billing=None, installed=True, unavailable=None):
    return dict(coding_agent=name, installed_and_usable=installed,
                review_unavailable_reason=unavailable, native_billing_is_plan=billing, models=list(models))


opus = model("claude-opus-5-5", "anthropic")
astra = model("gpt-6.3-astra", "openai", plan=True, provider="chatgpt-plan")
sol = model("gpt-6.2-sol", "openai", efforts=("medium", "high", "xhigh", "max"))
gemini = model("gemini-4-neon", "google", provider="vertex")
grok = model("grok-review", "xai")
fusion = model("fusion", "fusion", efforts=("default",))
claude = harness("claude-code", opus)
copilot = harness("copilot", opus, sol, gemini, fusion)
pi = harness("pi", opus, astra, sol, gemini)
codex = harness("codex", astra)
author = dict(coding_agent="pi", model=gemini["model"], model_family=gemini["model_family"])

with tempfile.TemporaryDirectory(dir=scratch) as temp:
    root = Path(temp)
    fixture = root / "capabilities.json"
    report = root / "first-report.json"
    stub = root / "lucidos"
    stub.write_text("""#!/usr/bin/env bash
set -eu
[[ "$1 $2" = 'review capabilities' ]]
if [[ -n "$PROBE_ERROR" ]]; then
    printf '%s\\n' "$PROBE_ERROR" >&2
    exit 1
fi
cat "$CAPABILITIES_FIXTURE"
""")
    stub.chmod(0o755)
    env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", CAPABILITIES_FIXTURE=str(fixture))

    def invoke(*args, panel=3, cycle="plan", scope="full", error=""):
        size = () if "--replacement" in args else ("--panel", str(panel))
        return subprocess.run([script, "--cycle", cycle, "--scope", scope, *size, *args],
                              env=dict(env, PROBE_ERROR=error), text=True, capture_output=True)

    def roster(*harnesses, slots, **opts):
        fixture.write_text(json.dumps(dict(author=author, harnesses=harnesses)))
        result = invoke("--capabilities", fixture, *opts.pop("extra", ()), **opts)
        expected = [item for slot in slots for item in ("--slot", slot)]
        assert (result.returncode, result.stdout.splitlines()) == (0, expected), result

    def slot(h, m, effort="medium"):
        return f"{h['coding_agent']}:{m['model']}:{effort}"

    roster(copilot, pi, codex, slots=[slot(pi, opus), slot(pi, astra), slot(pi, gemini)])
    roster(pi, cycle="harden", slots=[slot(pi, opus), slot(pi, astra, "high"), slot(pi, gemini)])
    roster(pi, dict(claude, native_billing_is_plan=True), copilot,
           slots=[slot(claude, opus), slot(pi, astra), slot(pi, gemini)])
    for billing in (None, False):
        roster(pi, dict(claude, native_billing_is_plan=billing), copilot,
               slots=[slot(pi, opus), slot(pi, astra), slot(pi, gemini)])
    gateway_opus = dict(opus, route_is_plan=False, route_provider="claude-gateway")
    roster(harness("pi", gateway_opus, astra, gemini), claude,
           slots=[slot(pi, opus), slot(pi, astra), slot(pi, gemini)])
    plan_pi_opus = dict(opus, route_is_plan=True, route_provider="github-copilot")
    roster(harness("pi", plan_pi_opus, astra, gemini), dict(claude, native_billing_is_plan=True),
           slots=[slot(pi, opus), slot(pi, astra), slot(pi, gemini)])
    roster(harness("pi", sol), copilot, cycle="harden",
           slots=[slot(copilot, opus), slot(pi, sol, "high"), slot(copilot, gemini)])
    roster(harness("pi", astra, sol), panel=1, scope="delta", cycle="harden", slots=[slot(pi, astra)])
    roster(harness("pi", dict(astra, efforts=["high"]), sol), panel=1, slots=[slot(pi, sol)])
    roster(harness("pi", dict(sol, efforts=["xhigh", "max"])), copilot, panel=2,
           slots=[slot(copilot, opus), slot(copilot, sol)])
    roster(harness("pi", grok), slots=[slot(pi, grok)])
    roster(harness("copilot", fusion), slots=[slot(copilot, fusion, "default")])
    roster(harness("pi", astra, installed=False), harness("pi", gemini, unavailable="disabled"),
           codex, harness("copilot", fusion), slots=[slot(copilot, fusion, "default")])

    def verdict(m, findings):
        return dict(family="pi", model=m["model"], round=4,
                    verdict=dict(status="reviewed", findings=findings))

    blocking = dict(category="correctness", severity="blocking")
    edge = dict(category="correctness", severity="edge")
    report.write_text(json.dumps(dict(round=4, verdicts=[
        verdict(gemini, [blocking] * 5), verdict(opus, [edge] * 3), verdict(astra, [blocking]),
        dict(verdict(opus, [blocking] * 6), round=5),
    ])))
    roster(pi, panel=1, scope="delta", slots=[slot(pi, astra)], extra=("--round-one-report", report))
    roster(pi, panel=1, scope="delta", slots=[slot(pi, opus)])
    roster(harness("pi", gemini), panel=1, scope="delta", slots=[slot(pi, gemini)])
    roster(pi, panel=1, slots=[slot(pi, opus)])

    newer = model("claude-opus-5-6", "anthropic", efforts=("low", "medium", "high"))
    for scope in ("full", "delta"):
        roster(pi, harness("claude-code", opus, newer), copilot, scope=scope, cycle="harden",
               slots=[slot(claude, newer)], extra=("--replacement",))
    for missing in (dict(claude, installed_and_usable=False), dict(claude, review_unavailable_reason="off"), copilot):
        fixture.write_text(json.dumps(dict(author=author, harnesses=[pi, missing])))
        result = invoke("--replacement", "--capabilities", fixture)
        assert result.returncode and not result.stdout and "Claude Code" in result.stderr, result
    result = invoke("--replacement", error="error: unrecognized subcommand 'capabilities'")
    assert result.returncode and not result.stdout, result
    fixture.write_text(json.dumps(dict(author=author, harnesses=[pi])))

    result = invoke()
    assert (result.returncode, result.stdout.splitlines()) == (0, [
        "--slot", slot(pi, opus), "--slot", slot(pi, astra), "--slot", slot(pi, gemini),
    ]), result
    for message in (
        "error: unrecognized subcommand 'capabilities'\n\nUsage: lucidos review <COMMAND>",
        "lucidos: GET http://localhost/api/v1/review/capabilities returned 404 Not Found: ",
        "lucidos: GET http://localhost/api/v1/review/capabilities returned 405 Method Not Allowed: ",
        "Error: \"GET http://localhost/api/v1/review/capabilities returned 404 Not Found: \"",
        "Error: \"GET http://localhost/api/v1/review/capabilities returned 405 Method Not Allowed: \"",
    ):
        result = invoke(panel=2, error=message)
        assert (result.returncode, result.stdout.splitlines()) == (0, ["--reviewers", "2"]), result
        assert "legacy" in result.stderr.lower(), result
    for message in (
        "lucidos: GET http://localhost/api/v1/review/capabilities returned 500 Internal Server Error: 404 Not Found",
        "Error: \"GET http://localhost/api/v1/review/capabilities returned 500 Internal Server Error: 404 Not Found\"",
        "Error: \"GET http://localhost/api/v1/review/capabilities returned 403 Forbidden: \"",
        "Error: \"GET http://localhost/api/v1/review/capabilities failed to connect\"",
    ):
        result = invoke(error=message)
        assert result.returncode and not result.stdout and message in result.stderr, result
    fixture.write_text("not capabilities JSON")
    result = invoke()
    assert result.returncode and not result.stdout, result
    fixture.write_text(json.dumps(dict(author=author, harnesses=[codex])))
    result = invoke()
    assert result.returncode and not result.stdout and "no runnable" in result.stderr, result
    print("review roster: Pi, billing, effort caps, fallback families, delta ranking, and capability probing")
PY
