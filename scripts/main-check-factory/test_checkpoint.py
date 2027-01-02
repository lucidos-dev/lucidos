import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from uuid import UUID

import checkpoint
import controller
from ancestry import Ancestry
from test_controller import A, B, C, CHECK, D, FOREIGN, FIX, SOURCE, event, failure, landing, link, start


def history(*commits):
    return "\n".join(" ".join(commits[index:index + 2]) for index in range(len(commits)))


class GitAncestryTest(unittest.TestCase):
    def test_real_merge_matches_git_without_spawning_for_graph_members(self):
        with tempfile.TemporaryDirectory() as tmp:
            def git(*args):
                return subprocess.check_output(["git", "-C", tmp, *args], text=True).strip()

            def commit(title):
                git("commit", "--allow-empty", "-m", title)
                return git("rev-parse", "HEAD")

            git("init", "-b", "main")
            git("config", "user.email", "test@example.com")
            git("config", "user.name", "Test User")
            git("config", "commit.gpgsign", "false")
            root = commit("root")
            git("switch", "-c", "side")
            side = commit("side")
            git("switch", "main")
            main = commit("main")
            git("merge", "--no-ff", "--no-edit", "side")
            merge = git("rev-parse", "HEAD")
            git("switch", "-c", "off-main")
            off_main = commit("off main")

            graph = controller.load_ancestry(tmp)
            calls = []
            original = graph.fallback

            def fallback(tip, sha):
                calls.append((tip, sha))
                return original(tip, sha)

            graph.fallback = fallback
            for tip in (root, side, main, merge, off_main):
                for sha in (root, side, main, merge, off_main):
                    result = subprocess.run(
                        ["git", "-C", tmp, "merge-base", "--is-ancestor", sha, tip],
                        capture_output=True, check=False,
                    )
                    self.assertEqual(graph.contains(tip, sha), result.returncode == 0, (tip, sha))
            self.assertEqual(len(calls), 9)
            self.assertTrue(graph.contains(off_main, merge))
            self.assertEqual(len(calls), 9)
            with self.assertRaises(controller.OperationError):
                graph.contains(merge, FOREIGN)


class SequenceEngine:
    def __init__(self, events=()):
        self.rows = []
        self.generation = 0
        self.restore_boundary = None
        self.restore_id = None
        self.pages = []
        self.sealed = {}
        self.graph = history(D, C, B, A)
        self.append(*events)

    @property
    def stamp(self):
        return {"generation": self.generation, "restore_id": self.restore_id,
                "restore_boundary_sequence": self.restore_boundary}

    def append(self, *events):
        for row in events:
            sequence = len(self.rows) + 1
            self.rows.append({**row, "sequence": sequence, "id": str(UUID(int=sequence))})

    def command(self, *args, input_text=None):
        if args[0] == "git":
            if args[3] == "rev-parse":
                return self.graph.split()[0]
            return self.graph
        if args[2] == "projection-checkpoint":
            data = json.loads(input_text)
            if data["stamp"] != self.stamp:
                raise controller.OperationError("409")
            if data["operation"] == "seal":
                text = f"sealed-{len(self.sealed)}"
                self.sealed[text] = data["text"]
            else:
                text = self.sealed[data["text"]]
            return json.dumps({"text": text})
        assert args[:4] == ("lucidos", "events", "query", "--after-restore"), args
        limit = int(args[args.index("--limit") + 1])
        current = [row for row in self.rows if row["sequence"] > (self.restore_boundary or 0)]
        if "--after-sequence" not in args:
            rows = list(reversed(current))
            if "--before-event-id" in args:
                anchor = args[args.index("--before-event-id") + 1]
                index = next(i for i, row in enumerate(rows) if row["id"] == anchor)
                rows = rows[index + 1:]
            return json.dumps({"events": rows[:limit], **self.stamp})
        after = int(args[args.index("--after-sequence") + 1])
        through = len(self.rows)
        if "--through-sequence" in args:
            through = int(args[args.index("--through-sequence") + 1])
        self.pages.append(after)
        rows = [row for row in current if after < row["sequence"] <= through]
        if "--event-id" in args:
            anchor = args[args.index("--event-id") + 1]
            rows = [row for row in rows if row["id"] == anchor]
            if not rows:
                raise controller.OperationError("404")
        return json.dumps({"events": rows[:limit], "through_sequence": through, **self.stamp})


class CheckpointTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        self.path = self.directory / checkpoint.FILE_NAME
        self.engine = SequenceEngine()
        command = patch.object(controller, "command", side_effect=self.engine.command)
        command.start()
        self.addCleanup(command.stop)

    def snapshot(self):
        return controller.snapshot(SOURCE, self.directory)

    def test_resume_matches_every_field_across_page_and_fold_boundaries(self):
        events = [
            landing(A, B, "landing"), start(), link(), failure(),
            event("FactoryMainCheckRepairStarted", check_id="check", fix_thread_id="replacement"),
            event("FactoryMainCheckStandingApplyResolved", check_id="check", fix_thread_id="replacement"),
            event("SuccessorThreadSpawned", thread_id="replacement", successor_thread_id=FIX),
            event("ThreadArchived", thread_id=FIX),
            event("ThreadUnarchived", thread_id=FIX),
            event("ThreadsDeleted", thread_ids=["unused"]),
            landing(B, C, FIX), start("next", B, C),
            event("FactoryMainCheckPassed", check_id="next", flaky_fix_thread_id=FIX,
                  flaky=[{"name": "retries"}]),
            landing(C, D), start("running", C, D),
        ]
        with patch.object(controller, "PAGE_SIZE", 2):
            for split in range(1, len(events)):
                with self.subTest(split=split):
                    self.path.unlink(missing_ok=True)
                    self.engine.rows.clear()
                    self.engine.pages.clear()
                    self.engine.append(*events[:split])
                    self.assertEqual(self.snapshot(), controller.snapshot(SOURCE))
                    self.engine.append(*events[split:])
                    self.engine.pages.clear()
                    self.assertEqual(self.snapshot(), controller.snapshot(SOURCE))
                    self.assertEqual(self.engine.pages[:2], [split - 1, split])
                    self.assertNotIn(0, self.engine.pages[1:])
                    self.assertNotIn("checked_targets", self.path.read_text())

    def test_restore_with_same_floor_discards_checkpoint(self):
        self.engine.append(landing(A, B), start(), link(), failure())
        self.engine.restore_boundary = 1
        self.engine.restore_id = str(UUID(int=8))
        self.assertIsNotNone(self.snapshot().red)
        self.engine.restore_id = str(UUID(int=9))
        self.engine.pages.clear()
        self.assertEqual(self.snapshot(), controller.snapshot(SOURCE))
        self.assertEqual(self.engine.pages[0], 0)

    def test_generation_change_during_resume_replaces_checkpoint_at_same_horizon(self):
        self.engine.append(landing(A, B))
        self.snapshot()
        original = self.engine.command

        def change_generation_on_tail(*args, **kwargs):
            if "--after-sequence" in args and "--through-sequence" not in args:
                if args[args.index("--after-sequence") + 1] == "1":
                    self.engine.generation = 1
            return original(*args, **kwargs)

        with patch.object(controller, "command", side_effect=change_generation_on_tail):
            self.snapshot()
        self.assertEqual(json.loads(self.path.read_text())["stamp"], self.engine.stamp)
        self.assertEqual(len(self.engine.sealed), 2)

    def test_head_advancing_during_sequence_replay_queues_the_new_landing(self):
        self.engine.graph = history(B, A)
        self.engine.append(landing(A, B))
        original = self.engine.command

        def land_during_replay(*args, **kwargs):
            if "--after-sequence" in args and self.engine.graph == history(B, A):
                self.engine.graph = history(C, B, A)
                self.engine.append(landing(B, C))
            return original(*args, **kwargs)

        with patch.object(controller, "command", side_effect=land_during_replay):
            self.assertEqual(self.snapshot().queued["to_sha"], C)

    def test_version_one_checkpoint_replays_historical_unlinked_abandonment(self):
        self.engine.graph = history(B, A)
        self.engine.append(landing(A, B), start(),
                           event("FactoryMainCheckAbandoned", check_id=CHECK))
        with patch.object(checkpoint, "VERSION", 1):
            self.snapshot()
        # Model the old reducer's sealed state, which discarded the unchecked range.
        for key, text in self.engine.sealed.items():
            encoded = json.loads(text)
            encoded["state"].update(checked_targets=[B], queued=None)
            self.engine.sealed[key] = json.dumps(encoded)
        self.engine.pages.clear()
        actual = self.snapshot()
        self.assertEqual(self.engine.pages[0], 0)
        self.assertEqual(actual, controller.snapshot(SOURCE))
        self.assertEqual(actual.queued, {"from_sha": A, "to_sha": B})
        self.assertNotIn(B, actual.checked_targets)
        self.assertEqual(self.snapshot(), actual)

    def test_missing_corrupt_and_incompatible_files_replay(self):
        self.engine.append(landing(A, B))
        for contents in (None, "{", json.dumps({"version": -1})):
            with self.subTest(contents=contents):
                self.path.unlink(missing_ok=True)
                if contents is not None:
                    self.path.write_text(contents)
                self.engine.pages.clear()
                self.assertEqual(self.snapshot(), controller.snapshot(SOURCE))
                self.assertEqual(self.engine.pages[0], 0)

    def test_restore_between_tail_pages_restarts_the_replay(self):
        self.engine.append(landing(A, B))
        self.snapshot()
        self.engine.append(landing(B, C), landing(C, D))
        original = self.engine.command

        def restore_after_first_page(*args, **kwargs):
            answer = original(*args, **kwargs)
            if "--after-sequence" in args and "--event-id" not in args:
                after = int(args[args.index("--after-sequence") + 1])
                if after == 1 and self.engine.restore_boundary is None:
                    self.engine.restore_boundary = 2
                    self.engine.restore_id = str(UUID(int=8))
            return answer

        with patch.object(controller, "command", side_effect=restore_after_first_page), \
                patch.object(controller, "PAGE_SIZE", 1):
            self.assertEqual(self.snapshot(), controller.snapshot(SOURCE))
        self.assertEqual(self.engine.pages[-2:], [0, 3])

    def test_deletion_with_surviving_anchor_refolds(self):
        self.engine.append(landing(A, B), event("ThreadArchived", thread_id=FIX))
        self.assertIsNotNone(self.snapshot().queued)
        self.engine.rows = self.engine.rows[1:]
        self.engine.generation += 1
        self.assertIsNone(self.snapshot().queued)

    def test_missing_anchor_refolds(self):
        self.engine.append(landing(A, B))
        self.snapshot()
        self.engine.rows.clear()
        self.engine.pages.clear()
        self.assertIsNone(self.snapshot().queued)
        self.assertEqual(self.engine.pages, [0, 0])

    def test_main_advancement_can_make_a_historical_landing_eligible(self):
        self.engine.graph = history(B, A)
        self.engine.append(landing(B, C))
        self.assertIsNone(self.snapshot().queued)
        self.engine.graph = history(C, B, A)
        self.engine.pages.clear()
        self.assertEqual(self.snapshot(), controller.snapshot(SOURCE))
        self.assertEqual(self.engine.pages[0], 0)

    def test_failed_atomic_replace_leaves_previous_checkpoint(self):
        self.engine.append(landing(A, B))
        self.snapshot()
        old = self.path.read_bytes()
        self.engine.append(landing(B, C))
        with patch.object(checkpoint.os, "replace", side_effect=OSError("disk full")):
            self.assertEqual(self.snapshot(), controller.snapshot(SOURCE))
        self.assertEqual(self.path.read_bytes(), old)
        self.assertEqual(list(self.directory.iterdir()), [self.path])

    def test_legacy_envelope_and_sequence_service_failure_replay_without_checkpoint(self):
        self.engine.append(landing(A, B))
        def old_command(*args, **kwargs):
            return self.engine.command(*(args[:8] if "--after-sequence" in args else args), **kwargs)

        def unavailable(*args, **kwargs):
            if "--after-sequence" in args:
                raise controller.OperationError("503")
            return self.engine.command(*args, **kwargs)

        for command in (old_command, unavailable):
            with patch.object(controller, "command", side_effect=command):
                self.assertEqual(self.snapshot(), controller.snapshot(SOURCE))
                self.assertFalse(self.path.exists())
