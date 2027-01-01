#!/usr/bin/env bash
# main_check.sh: the pure half of scripts/main-check.sh (ADR 0464).
#
# The main check runs `e2e-github.sh main-check --commit <sha>` and reads its
# log. These functions turn that log into the protocol the engine reads:
#   main-check run <url> <branch>  as soon as the workflow run is found
#   main-check tests-started       once the run's first test job starts
#   main-check verdict <json>      always the last line
#
# Sourced by scripts/main-check.sh. Tested by scripts/lib/main_check_test.sh.

# shellcheck source=scripts/lib/e2e_flaky.sh
source "$(dirname "${BASH_SOURCE[0]}")/e2e_flaky.sh"
# shellcheck source=scripts/lib/e2e_github.sh
source "$(dirname "${BASH_SOURCE[0]}")/e2e_github.sh"

MAIN_CHECK_RUN_PREFIX="main-check run "
MAIN_CHECK_TESTS_STARTED_LINE="main-check tests-started"
MAIN_CHECK_VERDICT_PREFIX="main-check verdict "
# How much failure output the verdict carries. The full log stays on disk.
MAIN_CHECK_TAIL_LINES_PER_PHASE=25
MAIN_CHECK_TAIL_MAX_CHARS=4000
MAIN_CHECK_SUMMARY_MAX_CHARS=2000
# What the verdict says of each failed test. Names are never cut. The error
# heads share one budget, so a red with many failures still fits a prompt.
MAIN_CHECK_NAME_MAX_CHARS=200
MAIN_CHECK_DETAIL_LINES=16
MAIN_CHECK_DETAIL_BUDGET_CHARS=8000

# main_check_verdict <driver-exit>: pass, fail or no-verdict.
main_check_verdict() {
    e2e_github_rc_outcome "$1"
}

# main_check_exit <verdict>: the exit code main-check.sh ends with.
main_check_exit() {
    case "$1" in
        pass) echo 0 ;;
        fail) echo 1 ;;
        *) echo "$E2E_GITHUB_NO_VERDICT_EXIT" ;;
    esac
}

# main_check_follow <log>: copy the driver's output into <log>, and print the
# run line the moment the driver names its run, and the tests-started line the
# moment its first test job starts. It ignores SIGTERM and SIGUSR2
# and reads until the driver closes its output: engine shutdown signals the
# whole group, and the driver's cleanup still writes to this pipe.
main_check_follow() {
    local log="$1" line
    trap '' TERM USR2
    while IFS= read -r line; do
        printf '%s\n' "$line" >>"$log"
        case "$line" in
            "$E2E_GITHUB_LINKED_MARK"*) printf '%s%s\n' "$MAIN_CHECK_RUN_PREFIX" "${line#"$E2E_GITHUB_LINKED_MARK"}" ;;
            "$E2E_GITHUB_TESTS_STARTED_MARK") printf '%s\n' "$MAIN_CHECK_TESTS_STARTED_LINE" ;;
        esac
    done
}

# main_check_verdict_line <verdict> <driver-exit> <log>: the last line of
# main-check.sh. The run URL, summary and tail come from the log.
main_check_verdict_line() {
    python3 - "$1" "$2" "$3" "$E2E_GITHUB_LINKED_MARK" \
        "$MAIN_CHECK_TAIL_LINES_PER_PHASE" "$MAIN_CHECK_TAIL_MAX_CHARS" "$MAIN_CHECK_VERDICT_PREFIX" \
        "$MAIN_CHECK_NAME_MAX_CHARS" "$MAIN_CHECK_DETAIL_LINES" "$MAIN_CHECK_DETAIL_BUDGET_CHARS" \
        "$E2E_FLAKY_ENGINE_MARK" "$E2E_FLAKY_END_MARK" "$E2E_GITHUB_NO_VERDICT_EXIT" \
        "$E2E_GITHUB_SHARD_VERDICTS_MARK" "$MAIN_CHECK_SUMMARY_MAX_CHARS" <<'PY'
import json, re, sys

(verdict, rc, log_path, linked, per_phase, max_chars, prefix, name_max, detail_lines,
 detail_budget, flaky_mark, flaky_end, no_verdict_rc, shard_mark, summary_max) = sys.argv[1:]
per_phase, max_chars, summary_max = int(per_phase), int(max_chars), int(summary_max)
name_max, detail_lines, detail_budget = int(name_max), int(detail_lines), int(detail_budget)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
try:
    lines = open(log_path, errors="replace").read().splitlines()
except OSError:
    lines = []

def shard_reason(slug):
    reason, sep, task = slug.partition(":")
    if reason == "-":
        return "not recorded"
    return reason.replace("-", " ") + (f": {task}" if sep else "")

run_url = error = settlement_error = None
sections, phase_rcs, report_rows, no_verdict = {}, {}, [], []
phase = table = None
has_shards = False
for line in lines:
    text = line.strip()
    if line.startswith(linked):
        run_url = (line[len(linked):].split() or [None])[0]
    if text.startswith("ERROR:"):
        error = text[len("ERROR:"):].strip()
        if has_shards:
            settlement_error = error

    if text in ("── Per-project exit codes ──", shard_mark):
        phase, table = None, text
        has_shards = has_shards or text == shard_mark
        continue
    if table == shard_mark:
        row = re.fullmatch(r"  (\S+) (\S+) (\S+) \S+ (\d+) (\S+)", line)
        if row:
            shard, suite, project, shard_rc, reason = row.groups()
            if shard_rc == no_verdict_rc:
                shard_phase = f"browser {project}" if suite == "browser" else shard
                no_verdict.append(dict(phase=shard_phase, shard=shard, reason=shard_reason(reason)))
            continue
    elif table is not None:
        row = re.fullmatch(r"  (\S+): (\d+|UNKNOWN.*)", line)
        if row:
            project, project_rc = row.groups()
            if project_rc.isdecimal():
                phase_rcs[f"browser {project}"] = project_rc
            continue
    if text:
        table = None

    header = re.fullmatch(r"══ (.+) ══", text)
    if header:
        title = header[1].removesuffix(" (GitHub)")
        phase = title.replace("browser: ", "browser ", 1)
        sections[phase] = (title, [])
    elif phase is not None:
        sections[phase][1].append(line)
    report_rows.append((phase, line))
    exit_line = re.fullmatch(r"── (.+) exit code: (\d+) ──", text)
    if exit_line and exit_line[1] == phase:
        phase_rcs[phase] = exit_line[2]

failed_phases = {phase: code for phase, code in phase_rcs.items() if code not in ("0", no_verdict_rc)}
missing_phases = {phase for phase, code in phase_rcs.items() if code == no_verdict_rc}
if not has_shards:
    no_verdict = [dict(phase=phase, shard=None, reason="not recorded")
                  for phase in phase_rcs if phase in missing_phases]

def last(n, rows):
    return rows[-n:] if n else []

def block_head(rows):
    """The first lines of an error block, without its blank lines."""
    kept = [r.strip() for r in rows if r.strip()]
    return "\n".join(kept[:detail_lines])

def cargo_blocks(body, first):
    """The panic block of each test in a `cargo test` section, by test name.
    A test run twice keeps its first block when `first`, else its last."""
    blocks, current = {}, None
    for line in body:
        m = re.fullmatch(r"---- (\S+) stdout ----", line.strip())
        if m:
            current = None if first and m.group(1) in blocks else blocks.setdefault(m.group(1), [])
            if not first:
                current[:] = []
        elif line.strip() == "failures:" or line.startswith("test result:"):
            current = None
        elif current is not None:
            current.append(line)
    return blocks

def cargo_failures(body):
    """Fold appended retries per Cargo binary, then report each failed name once."""
    binaries = {}
    binary = None
    for line in body:
        header = re.fullmatch(r"\s*Running ((?:unittests |tests/).+)", line)
        if header:
            binary = header[1]
        binaries.setdefault(binary, []).append(line)

    failures = {}
    for rows in binaries.values():
        names = {}
        listing = False
        for line in rows:
            if line.strip() == "failures:":
                listing = True
                continue
            if listing:
                entry = re.fullmatch(r"    (\S+)", line)
                if entry:
                    names[entry[1]] = None
                    continue
                if not line.strip():
                    continue
                listing = False
            # An exact retry can pass while another test keeps the shard red.
            passed = re.fullmatch(r"test (\S+) \.\.\. ok", line)
            if passed:
                names.pop(passed[1], None)
        if names:
            blocks = cargo_blocks(rows, first=False)
            for name in names:
                failures[name] = block_head(blocks.get(name, []))
    return list(failures.items())

def engine_flaky(body):
    """Tests a shard's rerun passed, each with its first run's panic head."""
    names, listing = [], False
    for line in body:
        if line.strip() == flaky_mark:
            listing = True
        elif listing and line.strip() == flaky_end:
            listing = False
        elif listing and line.strip():
            names.append(line.strip())
    blocks = cargo_blocks(body, first=True)
    return [(name, block_head(blocks.get(name, []))) for name in names]

PW_HEADER = re.compile(r"  \d+\) (\[.+)")
PW_SUMMARY = re.compile(r"  (\d+) (failed|flaky|skipped|did not run|interrupted)")
PW_BLOCK_END = re.compile(r"\s+(attachment #|Error Context:|─{10,})")

def playwright_tests(body, group_name, last_attempt):
    """Tests a Playwright section lists under "N <group_name>", each with the
    error head of its last attempt, or of its first when not `last_attempt`."""
    listed, group = [], None
    for line in body:
        m = PW_SUMMARY.fullmatch(line.rstrip())
        if m:
            group = m.group(2)
        elif group == group_name and re.match(r"    \[", line):
            listed.append(line.strip())
        elif group and not line.startswith("    "):
            group = None
    blocks, current = {}, None
    for line in body:
        m = PW_HEADER.fullmatch(line.rstrip())
        if m:
            current = blocks[m.group(1).strip()] = []
        elif PW_SUMMARY.fullmatch(line.rstrip()):
            current = None
        elif current is not None:
            current.append(line)
    out = []
    for name in dict.fromkeys(listed):
        attempts = [[]]
        for line in blocks.get(name, []):
            if re.match(r"\s+Retry #\d+ ─", line):
                attempts.append([])
            else:
                attempts[-1].append(line)
        text = []
        for line in attempts[-1 if last_attempt else 0]:
            if PW_BLOCK_END.match(line):
                break
            text.append(line)
        out.append((re.sub(r"^\[[^\]]+\] › ", "", name), block_head(text)))
    return out

def shrink(found):
    """Entries as the verdict carries them: every name, the details within one budget."""
    cap = detail_budget // max(len(found), 1)
    return [
        {"suite": phase, "name": test[:name_max], "detail": detail[:cap]}
        for phase, test, detail in found
    ]

def detail_tail(rows):
    kept = [ANSI.sub("", row).strip() for row in rows if row.strip() and not row.startswith(linked)]
    return "\n".join(last(detail_lines, kept))

def failed_tests():
    found = []
    for phase, code in failed_phases.items():
        body = [ANSI.sub("", row) for row in sections.get(phase, (phase, []))[1]]
        parsed = playwright_tests(body, "failed", True) if phase.startswith("browser ") else cargo_failures(body)
        if not parsed:
            parsed = [(f"{phase} exited {code} without naming a failed test", detail_tail(body))]
        found += [(phase, test, detail) for test, detail in parsed]
    if not found:
        found.append(("run", f"run exited {rc} without a report", detail_tail(tail_rows)))
    return shrink(found)

def flaky_tests():
    found = []
    for phase, (_, body) in sections.items():
        body = [ANSI.sub("", row) for row in body]
        parse = (lambda b: playwright_tests(b, "flaky", False)) if phase.startswith("browser ") else engine_flaky
        found += [(phase, test, detail) for test, detail in parse(body)]
    return shrink(found)

def bounded_tail(rows, notes):
    # Reserve room for whole note lines before trimming the diagnostic output.
    parts, remaining = [], max_chars
    for note in notes:
        if len(note) > remaining:
            break
        parts.append(note)
        remaining -= len(note) + 1
    output = "\n".join(rows)
    if output and remaining > 0:
        parts.insert(0, output[-remaining:])
    return "\n".join(parts)

missing = [f"{row['shard'] or row['phase']} ({row['reason']})" for row in no_verdict]
missing_summary = "No verdict: " + ", ".join(missing) + "." if missing else ""
if verdict == "pass":
    summary, tail_rows = "Every suite passed.", []
elif verdict == "fail":
    summary = ("Failed: " + ", ".join(failed_phases) + ".") if failed_phases else f"The run failed (exit {rc})."
    if missing_summary:
        summary += " " + missing_summary
    tail_rows = []
    for phase, (title, body) in sections.items():
        if phase in failed_phases:
            tail_rows += [f"══ {title} ══"] + last(per_phase, body)
    if not tail_rows:
        tail_rows = last(2 * per_phase, [row for phase, row in report_rows if phase not in missing_phases])
else:
    summary = " ".join(filter(None, (settlement_error, missing_summary if has_shards else "")))
    summary = summary or error or f"The run produced no verdict (exit {rc})."
    tail_rows = last(per_phase, [row for _, row in report_rows])

if len(summary) > summary_max:
    summary = summary[:summary_max - 1] + "…"
failures = failed_tests() if verdict == "fail" else []
flaky = flaky_tests() if verdict != "no-verdict" else []
tail = bounded_tail(tail_rows, [f"No verdict: {note}" for note in missing] if verdict != "pass" else [])
print(prefix + json.dumps({
    "verdict": verdict,
    "run_url": run_url,
    "summary": summary,
    "tail": tail,
    "failed_phases": list(failed_phases),
    "no_verdict": no_verdict,
    "failures": failures,
    "flaky": flaky,
    "log": log_path,
}))
PY
}
