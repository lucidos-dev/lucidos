#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHONDONTWRITEBYTECODE=1 python3 - "$SCRIPT_DIR/../review-budget.sh" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

budget = Path(sys.argv[1]).resolve()
scratch = budget.parents[1] / ".lucidos"
scratch.mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=scratch) as temp:
    cwd = Path(temp)
    def git(*args):
        return subprocess.check_output(["git", "-C", temp, *args], text=True).strip()
    def put(path, text):
        file = cwd / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)
    def commit(label):
        git("add", ".")
        git("commit", "-qm", label)
        return git("rev-parse", "HEAD")
    def measure(*args):
        return json.loads(subprocess.check_output([budget, *args, "--no-emit"], cwd=cwd))

    git("init", "-q")
    git("config", "user.name", "Review Fixture")
    git("config", "user.email", "review@example.test")
    git("config", "commit.gpgsign", "false")
    git("commit", "--allow-empty", "-qm", "base")
    base = git("rev-parse", "HEAD")
    put("src/panel.ts", "export const label = 'Copy';\n" * 2_000)
    copy_head = commit("large copy edit")
    put("src/worker.ts", "export function start() { return voiceStream.write(audioFrame); }\n" * 30)
    voice_head = commit("small real-time voice edit")
    put("src/service.rs", "pub fn configure(x: Config) -> Result<Config, Error> { Ok(x) }\n" * 30)
    standard_head = commit("normal code edit")

    copy = measure("change", base, copy_head)
    voice = measure("change", copy_head, voice_head)
    standard = measure("change", voice_head, standard_head)
    assert copy == measure("change", base, copy_head)
    assert voice["score"] > copy["score"], (voice, copy)
    assert voice["lines"] == 30 and "realtime-media" in voice["logic"], voice
    assert [row["panel"] for row in [copy, standard, voice]] == [1, 2, 3], (copy, standard, voice)

    put("docs/plan.md", "# Caption envelopes\n\n### Logic Types\n\n- realtime-media\n")
    plan = measure("plan", "docs/plan.md")
    assert plan["panel"] == voice["panel"] and "realtime-media" in plan["logic"], plan

    # Replay the observed max-round histogram by initial panel from the analysis.
    histogram = [{1: 13, 2: 1}, {1: 104, 2: 29, 3: 10, 4: 4, 5: 2, 6: 3, 8: 1},
                 {1: 25, 2: 14, 3: 5, 4: 7, 5: 3, 6: 3, 7: 2, 9: 1, 10: 1}]
    parents = sum(sum(bucket.values()) for bucket in histogram)
    hits = sum(count for value, bucket in zip((copy, standard, voice), histogram)
               for rounds, count in bucket.items() if rounds >= value["cap"])
    assert parents == 228 and 0 < hits / parents < 0.03, (hits, parents)
    assert copy["cap"] < standard["cap"] < voice["cap"]

    # A failing telemetry emit warns on stderr without discarding the computed budget.
    bin_dir = cwd / "bin"
    bin_dir.mkdir()
    stub = bin_dir / "lucidos"
    stub.write_text("#!/usr/bin/env bash\nexit 1\n")
    stub.chmod(0o755)
    env = dict(os.environ, LUCIDOS_THREAD_ID="t1", PATH=f"{bin_dir}:{os.environ['PATH']}")
    emitted = subprocess.run([budget, "change", copy_head, voice_head], cwd=cwd, env=env, text=True, capture_output=True)
    assert emitted.returncode == 0 and json.loads(emitted.stdout) == voice, (emitted.returncode, emitted.stdout, emitted.stderr)
    assert "could not emit ReviewBudgetComputed" in emitted.stderr, emitted.stderr
    print(f"review budget: {hits}/{parents} historical parents hit the backstop")
PY
