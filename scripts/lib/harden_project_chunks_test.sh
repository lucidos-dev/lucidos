#!/usr/bin/env bash
# Runs harden-project-chunks.sh in throwaway repositories with invented folder
# names. `lucidos` is a stub that stores events in a file, two per page.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# An inherited GIT_DIR or GIT_INDEX_FILE would aim fixture commits at the caller's repo.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars)
PYTHONDONTWRITEBYTECODE=1 python3 - "$SCRIPT_DIR/../harden-project-chunks.sh" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(sys.argv.pop(1)).resolve()
CAP = int(subprocess.check_output([SCRIPT, "cap"]))
STUB = '''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
home = Path(os.environ["STUB_HOME"])
store = home / "events.json"
events = json.loads(store.read_text()) if store.exists() else []
args = sys.argv[1:]
def value(flag):
    return args[args.index(flag) + 1] if flag in args else None
if args[:2] == ["events", "query"]:
    if (home / "fail-query").exists():
        sys.exit("query failed")
    rows = [e for e in reversed(events) if e["event_type"] == value("--type")]
    if (cursor := value("--before-event-id")):
        rows = rows[[r["id"] for r in rows].index(cursor) + 1:]
    print(json.dumps(rows[:2]))
elif args[:2] == ["events", "emit"]:
    fail = home / "fail-emit-at"
    if fail.exists() and len(events) == int(fail.read_text()):
        sys.exit("emit failed")
    payload = json.loads(value("--payload"))
    events.append({"id": f"e{len(events)}", "event_type": args[2], "payload": payload,
                   "created": f"day {len(events)}",
                   "size": len(value("--payload").encode())})
    store.write_text(json.dumps(events))
    print('{"success": true}')
else:
    sys.exit(f"unexpected {args}")
'''


class Chunks(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        base = Path(temp.name)
        self.repo, self.home = base / "repo", base / "home"
        self.repo.mkdir()
        (self.home / "bin").mkdir(parents=True)
        stub = self.home / "bin/lucidos"
        stub.write_text(STUB)
        stub.chmod(0o755)
        self.env = dict(os.environ, STUB_HOME=str(self.home), LUCIDOS_THREAD_ID="t",
                        PATH=f"{self.home / 'bin'}:{os.environ['PATH']}")
        self.git("init", "-q")
        for name, value in (("user.name", "Fixture"), ("user.email", "f@example.test"),
                            ("commit.gpgsign", "false")):
            self.git("config", name, value)

    def git(self, *args):
        return subprocess.check_output(["git", "-C", self.repo, *args], text=True)

    def write(self, files):
        for path, content in files.items():
            target = self.repo / path
            target.parent.mkdir(parents=True, exist_ok=True)
            if isinstance(content, int):
                content = "".join(f"{path} {n}\n" for n in range(content))
            target.write_bytes(content if isinstance(content, bytes) else content.encode())
        self.git("add", "-A")
        self.git("commit", "-qm", "files")

    def run_script(self, *args, ok=True, history=True):
        env = dict(self.env)
        if not history:
            env.pop("LUCIDOS_THREAD_ID")
        done = subprocess.run([SCRIPT, *map(str, args)], cwd=self.repo, env=env, text=True,
                              capture_output=True)
        self.assertEqual(done.returncode == 0, ok, done.stderr)
        return done

    def plan(self, *args, **kw):
        plan = json.loads(self.run_script("plan", *args, **kw).stdout)
        self.latest = self.home / f"plan-{len(list(self.home.glob('plan-*')))}.json"
        self.latest.write_text(json.dumps(plan))
        return plan

    def record(self, plan, confirmed=(), missing=(), path=None, **kw):
        reports = Path(tempfile.mkdtemp(dir=self.home))
        for chunk in plan["chunks"]:
            if chunk["id"] not in missing:
                mine = [f["path"] for f in chunk["files"] if f["path"] in confirmed]
                (reports / f"{chunk['id']}.json").write_text(
                    json.dumps({"chunk": chunk["id"], "confirmed": mine}))
        return self.run_script("record", "--plan", path or self.latest, "--reports", reports, **kw)

    def paths(self, plan):
        return sorted({f["path"] for c in plan["chunks"] for f in c["files"]})

    def events(self):
        store = self.home / "events.json"
        return json.loads(store.read_text()) if store.exists() else []

    def test_every_tracked_file_is_accounted_for(self):
        self.write({
            "zig/one.zz": 10, "zig/deep/two.zz": CAP - 5, "top": 3, "empty": "",
            "pic.bin": b"\0\1\2", "out.zz": "// AUTO-GENERATED. Do not edit.\nx\n",
            "declared.json": "{}\n", ".gitattributes": "declared.json linguist-generated\n",
            "maker.zz": 'const HEAD = "// AUTO-GENERATED. Do not edit.";\n',
            "about.zz": "//! Writes the AUTO-GENERATED files.\nx\n",
            "odd name\n.zz": 1,
        })
        os.symlink("top", self.repo / "link")
        self.git("add", "-A")
        self.git("commit", "-qm", "link")
        plan = self.plan(".")
        skipped = {s["path"]: s["reason"] for s in plan["skipped"]}
        self.assertEqual(set(skipped), {"pic.bin", "out.zz", "declared.json", "link"})
        listed = self.paths(plan) + list(skipped) + plan["deferred"] + plan["swept"]
        self.assertEqual(sorted(listed), sorted(self.git("ls-files", "-z").split("\0")[:-1]))

    def test_chunks_respect_the_cap_and_split_big_files_without_gaps(self):
        size = 2 * CAP + 7
        self.write({"a/big.zz": size, "a/small.zz": 5, "b/x.zz": CAP - 1, "b/y.zz": 2})
        ranges = []
        for chunk in self.plan(".")["chunks"]:
            self.assertLessEqual(chunk["lines"], CAP)
            ranges += [f["range"] for f in chunk["files"] if f["path"] == "a/big.zz"]
        self.assertEqual(ranges, [[1, CAP], [CAP + 1, 2 * CAP], [2 * CAP + 1, size]])

    def test_a_folder_that_fits_stays_whole(self):
        half = CAP // 2 + 1
        self.write({"a/1.zz": half, "b/1.zz": half // 2, "b/2.zz": half // 2})
        chunks = [[f["path"] for f in c["files"]] for c in self.plan(".")["chunks"]]
        self.assertIn(["b/1.zz", "b/2.zz"], chunks)

    def test_open_findings_do_not_block_unread_files(self):
        self.write({f"m{n}/f.zz": CAP for n in range(1, 10)})
        first = self.plan(".")
        self.assertEqual(len(first["chunks"]), 8)
        self.assertEqual(first["deferred"], ["m9/f.zz"])
        self.record(first, confirmed=self.paths(first))
        second = self.plan(".")
        self.assertEqual(second["chunks"][0]["files"][0]["path"], "m9/f.zz")
        self.assertEqual(len(second["chunks"]), 8)

    def test_continue_advances_without_history(self):
        self.write({f"m{n}/f.zz": CAP for n in range(1, 10)})
        self.plan(".", history=False)
        self.assertEqual(self.paths(self.plan("--continue", self.latest, history=False)), ["m9/f.zz"])

    def test_a_split_file_is_never_divided_between_runs(self):
        self.write({**{f"m{n}/f.zz": CAP for n in range(1, 8)}, "n/big.zz": 2 * CAP})
        self.assertEqual(self.plan(".")["deferred"], ["n/big.zz"])
        self.write({"a/huge.zz": 9 * CAP})
        plan = self.plan("a", "m1")
        self.assertEqual((self.paths(plan), len(plan["chunks"])), (["a/huge.zz"], 9))

    def test_clean_needs_every_range(self):
        self.write({"big.zz": 3 * CAP, "z/other.zz": 5})
        plan = self.plan(".")
        self.record(plan, missing=[2])
        self.assertEqual(self.paths(self.plan(".")), ["big.zz"])
        self.record(self.plan("."))
        self.assertEqual(self.plan(".")["swept"], ["big.zz", "z/other.zz"])

    def test_a_finding_in_a_partly_read_file_revokes_clean(self):
        self.write({"big.zz": 3 * CAP})
        self.record(self.plan("."))
        self.assertEqual(self.plan(".")["chunks"], [])
        self.record(self.plan(".", "--again"), confirmed=["big.zz"], missing=[2])
        self.assertEqual(self.paths(self.plan(".")), ["big.zz"])
        self.record(self.plan("."))
        self.assertEqual(self.plan(".")["swept"], ["big.zz"])

    def test_identical_files_keep_their_own_outcome(self):
        for bad in ("a.zz", "b.zz"):
            with self.subTest(bad=bad):
                self.write({"a.zz": f"same {bad}\n", "b.zz": f"same {bad}\n"})
                self.record(self.plan("."), confirmed=[bad])
                self.assertEqual(self.paths(self.plan(".")), [bad])

    def test_the_later_plan_wins_whatever_the_order(self):
        self.write({"a.zz": 3})
        old = self.plan(".")
        old_file = self.latest
        self.record(self.plan("."), confirmed=["a.zz"])
        self.record(old, path=old_file)
        self.assertEqual(self.paths(self.plan(".")), ["a.zz"])

    def test_open_wins_a_tie_in_both_orders(self):
        self.write({"a.zz": 3})
        for order in ([(), ("a.zz",)], [("a.zz",), ()]):
            with self.subTest(order=order):
                (self.home / "events.json").unlink(missing_ok=True)
                plan = self.plan(".")
                for confirmed in order:
                    self.record(plan, confirmed=confirmed)
                self.assertEqual(self.paths(self.plan(".")), ["a.zz"])

    def test_the_outcome_belongs_to_the_content_that_was_read(self):
        self.write({"a.zz": 3, "b.zz": 3})
        plan = self.plan(".")
        self.write({"a.zz": 4})
        self.record(plan)
        self.assertEqual(self.paths(self.plan(".")), ["a.zz"])

    def test_a_finding_outside_the_chunk_is_recorded(self):
        self.write({"a/x.zz": 3, "b/y.zz": 3})
        self.record(self.plan("b"))
        self.plan("a")
        reports = self.home / "reports"
        reports.mkdir()
        args = ("record", "--plan", self.latest, "--reports", reports)
        (reports / "1.json").write_text(json.dumps({"chunk": 1, "confirmed": ["b/y.zz"]}))
        self.run_script(*args)
        self.assertEqual(self.paths(self.plan(".")), ["b/y.zz"])
        for wrong in ("typo.zz", "./a/x.zz", "a", "a/"):
            with self.subTest(wrong=wrong):
                (reports / "1.json").write_text(json.dumps({"chunk": 1, "confirmed": [wrong]}))
                self.assertIn(wrong, self.run_script(*args, ok=False).stderr)

    def test_a_finding_counts_when_no_chunk_was_read_in_full(self):
        self.write({"a.zz": 3, "b.zz": 3})
        self.record(self.plan("."))
        self.plan(".", "--again")
        reports = self.home / "reports"
        reports.mkdir()
        (reports / "partial.json").write_text(json.dumps({"chunk": None, "confirmed": ["a.zz"]}))
        self.run_script("record", "--plan", self.latest, "--reports", reports)
        again = self.plan(".")
        self.assertEqual((self.paths(again), again["swept"]), (["a.zz"], ["b.zz"]))

    def test_a_dirty_tree_is_refused(self):
        self.write({"a.zz": 3})
        (self.repo / "a.zz").write_text("changed\n")
        for command in (("plan", "."), ("status",)):
            with self.subTest(command=command):
                self.assertIn("uncommitted", self.run_script(*command, ok=False).stderr)

    def test_a_wrong_path_is_refused(self):
        self.write({"a.zz": 3})
        self.assertIn("nowhere", self.run_script("plan", "nowhere", ok=False).stderr)

    def test_history_is_read_past_the_first_page(self):
        self.write({f"f{n}.zz": 3 for n in range(5)})
        for n in range(5):
            self.record(self.plan(f"f{n}.zz"))
        self.assertEqual(len(self.plan(".")["swept"]), 5)

    def test_a_failed_query_is_not_an_empty_history(self):
        self.write({"a.zz": 3})
        (self.home / "fail-query").touch()
        self.run_script("plan", ".", ok=False)
        self.run_script("status", ok=False)

    def test_without_a_thread_every_file_is_unread_and_it_says_so(self):
        self.write({"a.zz": 3})
        self.record(self.plan("."))
        done = self.run_script("plan", ".", history=False)
        self.assertEqual(self.paths(json.loads(done.stdout)), ["a.zz"])
        self.assertIn("no sweep history", done.stderr)

    def test_large_records_split_and_a_repeat_is_harmless(self):
        self.write({f"{'d' * 60}/{n:04}.zz": f"{n}\n" for n in range(2000)})
        plan = self.plan(".")
        (self.home / "fail-emit-at").write_text("1")
        self.record(plan, ok=False)
        (self.home / "fail-emit-at").unlink()
        self.record(plan)
        self.assertEqual(len(self.plan(".")["swept"]), 2000)
        self.assertLess(max(e["size"] for e in self.events()), 64 * 1024)

    def test_status_shows_unread_folders_and_the_whole_tree_checks(self):
        self.write({"a/x.zz": CAP, "b/y.zz": 7, "c/z.zz": CAP})
        first = self.run_script("status").stdout
        self.assertIn("never", first)
        self.record(self.plan("a"))
        self.run_script("record", "--cross-cutting")
        second = self.run_script("status").stdout
        self.assertIn("last ran: day 1", second)
        self.assertNotIn("a/", second)
        self.assertRegex(second, r"7\s+0\s+b/")


unittest.main()
PY
