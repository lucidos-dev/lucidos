import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import controller
import status
from controller import Controller, OperationError
from state import fold


SOURCE = "/source"
A, B, C, D, FOREIGN = (c * 40 for c in "abcdf")
WORKFLOW = {"run_base": "https://github.com/example-org/example-repo/actions/runs/"}
URL = WORKFLOW["run_base"] + "42"
BRANCH = "e2e/20260101-120000-abcd"
CHECK, FIX = "check", "repair"


def event(kind, **payload):
    thread = payload.pop("thread_id", None)
    if kind.startswith("MainCheck") or kind in ("MainFollowed", "RemoteChangesLanded", "ThreadsDeleted"):
        payload = {"data": payload}
    return {"event_type": kind, "payload": payload, "thread_id": thread,
            "created": "2026-01-01T12:00:00Z"}


def start(check=CHECK, from_sha=A, to_sha=B, factory=True):
    return event(("Factory" if factory else "") + "MainCheckStarted",
                 check_id=check, from_sha=from_sha, to_sha=to_sha,
                 **({"branch": BRANCH} if factory else {}))


def link(factory=True):
    return event(("Factory" if factory else "") + "MainCheckRunLinked",
                 check_id=CHECK, branch=BRANCH, run_url=URL)


def failure(factory=True):
    return event(("Factory" if factory else "") + "MainCheckFailed", check_id=CHECK,
                 fix_thread_id=FIX, summary="Failed: engine.", failures=[{"name": "retry"}])


def landing(before, after, owner=None):
    return event("ChangeApplied", thread_id=owner, pre_merge_sha=before, landing_merge_sha=after)


class EventReadTest(unittest.TestCase):
    def test_status_from_a_host_shell_loads_only_post_restore_events(self):
        with tempfile.TemporaryDirectory() as workspace, patch.dict(
            "os.environ", {"LUCIDOS_WORKSPACE": workspace}, clear=True,
        ):
            config = controller.config_path()
            config.parent.mkdir(parents=True)
            config.write_text(json.dumps({"repository": "source"}))
            post_restore = {**landing(C, D), "sequence": 5}

            def command(*args):
                if args == ("lucidos", "repositories", "list"):
                    return json.dumps([{"name": "source", "path": SOURCE}])
                if args[:4] == ("lucidos", "events", "query", "--after-restore"):
                    return json.dumps({"events": [post_restore], "restore_boundary_sequence": 4})
                if args == ("git", "-C", SOURCE, "rev-list", "--topo-order", "--parents", "refs/heads/main"):
                    return "\n".join([f"{D} {C}", f"{C} {B}", f"{B} {A}", A])
                raise AssertionError(args)

            with patch.object(controller, "command", side_effect=command), patch(
                "sys.argv", ["status.py", "--json"],
            ), patch("sys.stdout", new_callable=io.StringIO) as out:
                status.main()
                result = json.loads(out.getvalue())
            self.assertIsNone(result["running"])
            self.assertIsNone(result["repair"])
            self.assertEqual(result["queued"], {"from_sha": C, "to_sha": D})

    def test_snapshot_stops_without_folding_when_the_boundary_is_unreadable(self):
        with patch.object(controller, "command", side_effect=OperationError("503")) as command:
            with self.assertRaisesRegex(OperationError, "503"):
                controller.snapshot(SOURCE)
        command.assert_called_once()
        self.assertIn("--after-restore", command.call_args.args)

    def test_paging_rejects_a_changed_restore_boundary(self):
        pages = [
            {"events": [{"id": "older", "sequence": 3}], "restore_boundary_sequence": 1},
            {"events": [], "restore_boundary_sequence": 3},
        ]
        with patch.object(controller, "PAGE_SIZE", 1), patch.object(
            controller, "command", side_effect=map(json.dumps, pages),
        ) as command:
            with self.assertRaisesRegex(OperationError, "restore boundary changed"):
                controller.query_events()
        self.assertEqual(command.call_args.args[-2:], ("--before-event-id", "older"))


class ControllerTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.state_dir = Path(scratch.name)
        self.retry_file = self.state_dir / "github-read-failure.json"
        self.ops = Mock(work_dir=self.state_dir)
        self.ops.branch.return_value = BRANCH
        self.ops.dispatch.return_value = URL
        self.ops.lookup.return_value = URL
        self.ops.read.return_value = None
        self.ops.repair_started.return_value = False
        self.events = []
        self.head = None

        def emit(kind, **payload):
            self.events.append(event(kind, **payload))

        self.ops.emit.side_effect = emit
        self.ops.snapshot.side_effect = self.state

    def state(self):
        return fold(self.events, SOURCE, {A, B, C, D}, self.head)

    def fire(self, age=0, auto_apply=False, allow_dispatch=True):
        return Controller(self.ops, auto_apply, allow_dispatch=allow_dispatch).tick(
            self.state(), now=1767268800 + age,
        )

    def add(self, *events):
        self.events.extend(events)

    def test_github_failure_streak_alerts_on_third_attempt_and_resets_on_success(self):
        for operation in ("lookup", "read"):
            with self.subTest(operation=operation):
                self.events = [start()] + ([link()] if operation == "read" else [])
                call = getattr(self.ops, operation)
                error = OperationError("GitHub temporarily unavailable.")
                call.side_effect = [error, error, error, error, None, error]

                for count in (1, 2):
                    with patch("sys.stderr", new_callable=io.StringIO) as stderr:
                        self.fire()
                    self.assertEqual(stderr.getvalue(), "")
                    self.assertEqual(json.loads(self.retry_file.read_text()), {
                        "check_id": CHECK, "operation": operation, "count": count,
                    })

                for _ in range(2):
                    with self.assertRaisesRegex(OperationError, "GitHub temporarily unavailable"):
                        self.fire()
                self.fire()
                self.assertFalse(self.retry_file.exists())
                self.fire()
                self.assertEqual(json.loads(self.retry_file.read_text())["count"], 1)

    def test_github_failure_streak_belongs_to_the_active_check_and_operation(self):
        self.add(start())
        self.ops.lookup.side_effect = OperationError("Lookup failed.")
        self.fire()
        self.fire()

        self.events = [start("next")]
        self.fire()
        self.assertEqual(json.loads(self.retry_file.read_text()), {
            "check_id": "next", "operation": "lookup", "count": 1,
        })
        self.fire()

        self.add(event("FactoryMainCheckRunLinked", check_id="next", branch=BRANCH, run_url=URL))
        self.ops.read.side_effect = OperationError("Read failed.")
        self.fire()
        self.assertEqual(json.loads(self.retry_file.read_text()), {
            "check_id": "next", "operation": "read", "count": 1,
        })

    def test_invalid_retry_state_fails_loudly(self):
        self.add(start(), link())
        self.retry_file.write_text("{")
        self.ops.read.side_effect = OperationError("Read failed.")
        with self.assertRaisesRegex(OperationError, "GitHub retry state"):
            self.fire()

    def test_retry_state_write_failure_fails_loudly_and_removes_staging_file(self):
        self.add(start(), link())
        self.ops.read.side_effect = OperationError("Read failed.")
        with patch.object(controller.os, "replace", side_effect=OSError("Disk full.")), \
                self.assertRaisesRegex(OSError, "Disk full"):
            self.fire()
        self.assertEqual(list(self.state_dir.iterdir()), [])

    def test_github_failure_at_deadline_abandons_and_alerts_before_next_dispatch(self):
        for operation, deadline, summary in (
            ("lookup", controller.LINK_DEADLINE_SECS, "The run never linked to GitHub."),
            ("read", controller.SETTLEMENT_DEADLINE_SECS, "GitHub settlement timed out."),
        ):
            with self.subTest(operation=operation):
                self.head = C
                self.events = [start(), landing(B, C)] + ([link()] if operation == "read" else [])
                self.ops.cleanup.reset_mock()
                self.ops.dispatch.reset_mock()
                getattr(self.ops, operation).side_effect = OperationError("GitHub read failed.")
                self.fire(age=deadline - 1)
                self.assertTrue(self.retry_file.exists())
                with patch("sys.stderr", new_callable=io.StringIO), \
                        self.assertRaisesRegex(OperationError, "GitHub read failed"):
                    self.fire(age=deadline)
                self.assertEqual(self.state().last["reason"], summary)
                self.assertIsNone(self.state().running)
                self.ops.cleanup.assert_called_once_with(BRANCH)
                self.ops.dispatch.assert_not_called()
                self.assertFalse(self.retry_file.exists())
                self.fire(age=deadline + 1)
                self.ops.dispatch.assert_called_once()
                self.assertEqual(self.state().running["to_sha"], C)
                self.assertEqual(self.state().running["from_sha"], A if operation == "lookup" else B)

    def test_carries_linked_legacy_run_and_red_owner(self):
        self.add(start(factory=False), link(False), failure(False),
                 event("MainCheckRepairStarted", check_id=CHECK, fix_thread_id=FIX),
                 start("follow-up", B, C, False),
                 event("MainCheckRunLinked", check_id="follow-up", branch=BRANCH, run_url=URL),
                 event("MainCheckSuperseded", check_id="follow-up", factory_handoff=True))
        self.ops.repair_started.return_value = True
        self.ops.read.return_value = {"verdict": "fail", "summary": "Failed: scripts."}
        self.fire()
        self.ops.spawn.assert_not_called()
        self.ops.dispatch.assert_not_called()
        self.assertEqual(self.state().red["fix_thread_id"], FIX)
        self.assertEqual(self.state().red["check_id"], "follow-up")

    def test_settles_a_linked_legacy_run_without_a_custody_seal(self):
        self.add(start(factory=False), link(False))
        self.ops.read.return_value = {"verdict": "pass"}
        self.fire()
        self.ops.read.assert_called_once()
        self.ops.dispatch.assert_not_called()
        self.assertIsNone(self.state().running)
        self.assertEqual(self.state().last["verdict"], "Passed")

    def test_duplicate_fires_settle_once_and_coalesce_new_landings(self):
        self.add(landing(A, B))
        self.fire()
        self.add(landing(B, C), landing(C, D), landing(B, C),
                 event("MainFollowed", repo="/other", from_sha=D, to_sha=FOREIGN))
        self.fire()
        self.ops.read.side_effect = [{"verdict": "pass"}, None, None]
        self.fire()
        self.fire()
        self.assertEqual([call.args[0]["to_sha"] for call in self.ops.dispatch.call_args_list],
                         [B, D])
        self.ops.cleanup.assert_called_once_with(BRANCH)
        self.assertEqual(self.state().running["from_sha"], B)

    def test_refused_tree_closes_immediately_and_waits_for_a_new_tip(self):
        self.head = B
        self.add(landing(A, B))
        self.ops.dispatch.return_value = "refused:private-data"
        with self.assertRaisesRegex(OperationError, "private-data"):
            self.fire()
        result = json.loads(self.render_status("--json"))
        self.assertEqual(result["state"], "unavailable")
        self.assertIsNone(result["running"])
        self.assertIsNone(result["repair"])
        self.assertIn("private-data", self.render_status())
        self.assertEqual(result["queued"], {"from_sha": A, "to_sha": B})
        for age in (1, controller.LINK_DEADLINE_SECS, controller.SETTLEMENT_DEADLINE_SECS):
            self.fire(age=age)
        self.ops.dispatch.assert_called_once()
        self.ops.lookup.assert_not_called()
        self.ops.cleanup.assert_not_called()
        self.assertEqual([row["event_type"] for row in self.events[1:]],
                         ["FactoryMainCheckStarted", "FactoryMainCheckAbandoned"])
        self.head = C
        self.add(landing(B, C))
        self.ops.dispatch.return_value = URL
        self.fire()
        self.assertEqual(self.state().running["from_sha"], A)
        self.assertEqual(self.state().running["to_sha"], C)
        self.ops.read.return_value = {"verdict": "pass"}
        self.fire()
        self.assertEqual(json.loads(self.render_status("--json"))["state"], "passed")

    def test_setup_refusal_retries_only_after_the_old_deadline(self):
        self.add(landing(A, B))
        self.ops.dispatch.return_value = "refused:preflight"
        with self.assertRaisesRegex(OperationError, "before push"):
            self.fire()
        self.fire(age=controller.LINK_DEADLINE_SECS - 1)
        self.ops.lookup.assert_not_called()
        self.ops.dispatch.assert_called_once()
        self.ops.dispatch.return_value = URL
        self.fire(age=controller.LINK_DEADLINE_SECS)
        self.assertEqual(self.state().running["run_url"], URL)

    def test_recovers_reserved_branch_after_lost_dispatch_reply(self):
        self.add(landing(A, B))
        self.ops.dispatch.side_effect = OperationError("dispatch reply was lost")
        with self.assertRaises(OperationError):
            self.fire()
        self.assertEqual(self.state().running["branch"], BRANCH)
        self.ops.lookup.side_effect = [None, URL]
        self.fire()
        self.ops.read.return_value = {"verdict": "pass"}
        self.fire(age=controller.LINK_DEADLINE_SECS)
        self.ops.dispatch.assert_called_once()
        self.assertEqual([call.args for call in self.ops.lookup.call_args_list], [(BRANCH,), (BRANCH,)])
        self.assertEqual(self.state().last["run_url"], URL)
        self.assertEqual(self.state().last["verdict"], "Passed")

    def test_lane_members_check_the_published_head_even_before_batch_notification(self):
        self.head = D
        self.add(landing(A, B))
        self.fire()
        self.ops.dispatch.assert_called_once()
        self.assertEqual(self.state().running["to_sha"], D)
        self.add(landing(B, C))
        self.ops.read.return_value = {"verdict": "pass"}
        self.fire()
        self.ops.dispatch.assert_called_once()
        self.assertIsNone(self.state().queued)

    def test_a_foreign_landing_cannot_queue_the_local_head(self):
        self.head = D
        self.add(landing(A, FOREIGN), event("MainFollowed", repo="/other", from_sha=A, to_sha=D))
        self.fire()
        self.ops.dispatch.assert_not_called()

    def test_follow_up_range_starts_after_the_checked_lane_tip(self):
        self.add(landing(A, B), start(to_sha=C),
                 event("FactoryMainCheckPassed", check_id=CHECK),
                 landing(B, C), landing(C, D))
        commits = (A, B, C, D)
        state = fold(self.events, SOURCE, set(commits), D,
                     lambda tip, sha: commits.index(sha) <= commits.index(tip))
        self.assertEqual(state.queued, {"from_sha": C, "to_sha": D})

    def test_unlinked_legacy_reservation_dispatches_only_the_followup_on_next_tick(self):
        self.add(start(factory=False), landing(B, C))
        self.fire()
        self.ops.lookup.assert_not_called()
        self.ops.dispatch.assert_not_called()
        self.assertEqual(self.state().queued, {"from_sha": B, "to_sha": C})
        self.fire()
        self.ops.dispatch.assert_called_once()
        self.assertEqual(self.state().running["to_sha"], C)

    def test_unlinked_abandonment_requeues_the_full_range_at_newer_head(self):
        self.add(start(), landing(B, C),
                 event("FactoryMainCheckAbandoned", check_id=CHECK))
        commits = (A, B, C, D)
        state = fold(self.events, SOURCE, set(commits), D,
                     lambda tip, sha: commits.index(sha) <= commits.index(tip))
        self.assertEqual(state.queued, {"from_sha": A, "to_sha": D})

    def test_linked_abandonment_does_not_requeue_same_tip(self):
        self.head = B
        self.add(start(), link(), event("FactoryMainCheckAbandoned", check_id=CHECK))
        self.fire()
        self.ops.dispatch.assert_not_called()
        self.assertIn(B, self.state().checked_targets)

    def test_idle_fire_dispatches_main_ahead_without_landing_event(self):
        self.head = C
        self.add(start(), link(), event("FactoryMainCheckPassed", check_id=CHECK))
        self.fire()
        self.ops.dispatch.assert_called_once()
        self.assertEqual(self.state().running["from_sha"], B)
        self.assertEqual(self.state().running["to_sha"], C)
        self.fire()
        self.ops.dispatch.assert_called_once()

    def test_idle_fire_dispatches_main_ahead_after_change_applied_without_merge_sha(self):
        self.head = C
        self.add(start(), link(), event("FactoryMainCheckPassed", check_id=CHECK),
                 event("ChangeApplied", thread_id="x", pre_merge_sha=None, landing_merge_sha=None))
        self.fire()
        self.ops.dispatch.assert_called_once()
        self.assertEqual(self.state().running["from_sha"], B)
        self.assertEqual(self.state().running["to_sha"], C)

    def test_fresh_workspace_without_prior_check_does_not_dispatch_head(self):
        self.head = C
        self.fire()
        self.ops.dispatch.assert_not_called()
        self.assertIsNone(self.state().queued)

    def test_dispatch_failure_waits_for_link_deadline_and_then_a_later_tick(self):
        self.head = B
        self.add(landing(A, B))
        self.ops.dispatch.side_effect = OperationError("dispatch failed")
        self.ops.lookup.side_effect = OperationError("lookup failed")
        with self.assertRaisesRegex(OperationError, "dispatch failed"):
            self.fire()
        self.fire(age=controller.LINK_DEADLINE_SECS - 1)
        with self.assertRaisesRegex(OperationError, "lookup failed"):
            self.fire(age=controller.LINK_DEADLINE_SECS)
        self.ops.dispatch.assert_called_once()
        self.assertIsNone(self.state().running)
        with self.assertRaisesRegex(OperationError, "dispatch failed"):
            self.fire(age=controller.LINK_DEADLINE_SECS + 1)
        self.assertEqual(self.ops.dispatch.call_count, 2)
        self.assertEqual(self.state().running["from_sha"], A)
        self.assertEqual(self.state().running["to_sha"], B)

    def test_settlement_cleans_up_and_starts_repair_before_later_dispatch(self):
        self.add(start(), link(), landing(B, C))
        self.ops.read.return_value = {"verdict": "pass", "flaky": [{"name": "retry"}]}
        self.fire()
        self.ops.cleanup.assert_called_once_with(BRANCH)
        self.ops.spawn.assert_called_once()
        self.ops.dispatch.assert_not_called()
        self.ops.repair_started.return_value = True
        self.fire()
        self.ops.dispatch.assert_called_once()
        self.assertEqual(self.state().running["to_sha"], C)

    def test_reservation_precedes_spawn_and_retries_same_id(self):
        self.add(start(), link(), failure())
        self.ops.spawn.side_effect = [OperationError("spawn reply lost"), None]
        with self.assertRaises(OperationError):
            self.fire()
        self.assertEqual(self.events[-1]["event_type"], "FactoryMainCheckRepairStarted")
        self.fire()
        self.assertEqual([call.args[0] for call in self.ops.spawn.call_args_list], [FIX, FIX])

    def test_recovers_spawn_without_repeating_it(self):
        self.add(start(), link(), failure())
        self.ops.spawn.side_effect = OperationError("spawn reply lost")
        with self.assertRaises(OperationError):
            self.fire()
        self.ops.repair_started.return_value = True
        self.fire()
        self.ops.spawn.assert_called_once()

    def test_deleted_successor_gets_one_durable_replacement(self):
        self.add(start(), link(), failure(),
                 event("SuccessorThreadSpawned", thread_id=FIX, successor_thread_id="successor"),
                 event("ThreadsDeleted", thread_ids=["successor"]))
        self.ops.spawn.side_effect = [OperationError("spawn reply lost"), None]
        with self.assertRaises(OperationError):
            self.fire()
        replacement = self.events[-1]["payload"]["fix_thread_id"]
        self.assertNotEqual(replacement, FIX)
        self.assertEqual(self.events[-1]["event_type"], "FactoryMainCheckRepairStarted")
        self.fire()
        self.assertEqual([call.args[0] for call in self.ops.spawn.call_args_list],
                         [replacement, replacement])

    def test_archive_waits_for_new_failure_before_replacing_the_owner(self):
        self.add(start(), link(), failure(), event("ThreadArchived", thread_id=FIX))
        self.fire()
        self.ops.spawn.assert_not_called()
        self.add(start("follow-up", B, C),
                 event("FactoryMainCheckRunLinked", check_id="follow-up", branch=BRANCH, run_url=URL))
        self.ops.read.return_value = {"verdict": "fail", "summary": "Failed again.",
                                      "failures": [{"name": "new failure"}]}
        self.fire()
        replacement = self.state().red["fix_thread_id"]
        self.assertNotEqual(replacement, FIX)
        self.ops.spawn.assert_called_once()
        self.assertEqual(self.ops.spawn.call_args.args[0], replacement)
        self.assertEqual([row["name"] for row in self.state().red["failures"]],
                         ["retry", "new failure"])

    def test_unarchiving_keeps_the_existing_owner(self):
        self.add(start(), link(), failure(), event("ThreadArchived", thread_id=FIX),
                 event("ThreadUnarchived", thread_id=FIX))
        self.ops.repair_started.return_value = True
        self.fire()
        self.assertEqual(self.state().red["fix_thread_id"], FIX)
        self.ops.spawn.assert_not_called()

    def test_a_flaky_pass_keeps_an_archived_flaky_owner_paused(self):
        self.add(start(), link(),
                 event("FactoryMainCheckPassed", check_id=CHECK, flaky_fix_thread_id=FIX,
                       flaky=[{"name": "flake"}]),
                 event("ThreadArchived", thread_id=FIX),
                 start("next", B, C),
                 event("FactoryMainCheckRunLinked", check_id="next", branch=BRANCH, run_url=URL))
        self.ops.read.return_value = {"verdict": "pass", "flaky": [{"name": "flake"}]}
        self.fire()
        self.assertEqual(self.state().flaky["fix_thread_id"], FIX)
        self.ops.spawn.assert_not_called()

    def test_standing_apply_refusal_is_visible_and_keeps_repair(self):
        self.add(start(), link(), failure())
        self.ops.arm_apply.side_effect = OperationError("Apply authority is missing")
        with patch("controller.print") as display:
            self.fire(auto_apply=True)
        self.ops.arm_apply.assert_called_once_with(FIX)
        self.assertIn("Apply authority is missing", str(display.call_args))
        self.assertEqual(self.state().red["fix_thread_id"], FIX)

    def test_flag_off_does_not_arm_standing_apply(self):
        self.add(start(), link(), failure())
        self.fire()
        self.ops.spawn.assert_called_once()
        self.ops.arm_apply.assert_not_called()

    def test_legacy_repair_without_an_apply_reservation_is_not_armed(self):
        self.add(start(factory=False), link(False), failure(False))
        self.ops.repair_started.return_value = True
        self.fire(auto_apply=True)
        self.ops.spawn.assert_not_called()
        self.ops.arm_apply.assert_not_called()

    def test_flaky_only_repair_never_arms_standing_apply(self):
        self.add(start(), link())
        self.ops.read.return_value = {"verdict": "pass", "flaky": [{"name": "retry"}]}
        self.fire(auto_apply=True)
        self.ops.spawn.assert_called_once()
        self.ops.arm_apply.assert_not_called()
        self.assertIsNone(self.state().red)

    def test_pass_with_flakes_keeps_standing_apply_on_the_red_repair(self):
        self.add(start(), link(), failure())
        self.fire(auto_apply=True)
        self.add(start("follow-up", B, C),
                 event("FactoryMainCheckRunLinked", check_id="follow-up", branch=BRANCH, run_url=URL))
        self.ops.read.return_value = {"verdict": "pass", "flaky": [{"name": "another test"}]}
        self.fire()
        state = self.state()
        self.assertIsNone(state.red)
        self.assertNotEqual(state.flaky["fix_thread_id"], FIX)
        self.assertEqual(self.ops.spawn.call_args.args[0], state.flaky["fix_thread_id"])
        self.ops.arm_apply.assert_called_once_with(FIX)
        close = next(row["payload"] for row in self.events
                     if row["event_type"] == "FactoryMainCheckRedClosed")
        self.assertEqual(close["fix_thread_id"], FIX)

    def test_fix_landing_closes_red_and_suppresses_stale_failure(self):
        self.add(start(), link(), failure(),
                 start("follow-up", B, C),
                 event("FactoryMainCheckRunLinked", check_id="follow-up", branch=BRANCH, run_url=URL))

        def read(_run):
            self.add(landing(C, D, FIX))
            return {"verdict": "fail", "summary": "The old tests failed."}

        self.ops.read.side_effect = read
        self.fire()
        self.ops.spawn.assert_not_called()
        self.assertIsNone(self.state().red)
        self.assertEqual(self.state().last["verdict"], "Failed")
        failed = next(row["payload"] for row in self.events
                      if row["event_type"] == "FactoryMainCheckFailed"
                      and row["payload"]["check_id"] == "follow-up")
        self.assertEqual(failed["superseded_by_fix"], FIX)
        self.assertNotIn("fix_thread_id", failed)
        self.assertIsNone(self.state().running)
        self.fire()
        self.assertEqual(self.state().running["to_sha"], D)

    def test_a_repair_reported_late_does_not_supersede_a_check_of_its_landing(self):
        self.add(start(), link(), failure(),
                 start("follow-up", B, D),
                 event("FactoryMainCheckRunLinked", check_id="follow-up", branch=BRANCH, run_url=URL),
                 landing(B, C, FIX))
        state = fold(self.events, SOURCE, {A, B, C, D}, D,
                     contains=lambda tip, sha: (tip, sha) == (D, C))
        self.assertIsNone(state.red)
        self.assertNotIn("superseded_by_fix", state.running)

    def test_a_repair_reported_late_keeps_a_failure_that_includes_its_landing(self):
        self.add(start(), link(), failure(),
                 start("follow-up", B, D),
                 event("FactoryMainCheckFailed", check_id="follow-up", fix_thread_id=FIX,
                       failures=[{"name": "still failing"}]),
                 landing(B, C, FIX))
        state = fold(self.events, SOURCE, {A, B, C, D}, D,
                     contains=lambda tip, sha: (tip, sha) == (D, C))
        self.assertEqual(state.red["check_id"], "follow-up")
        self.assertEqual(state.closures, {})

    def render_status(self, *args):
        config = self.state_dir / "status-config.json"
        config.write_text("{}")
        with (patch.object(status, "config_path", return_value=config),
              patch.object(status, "resolve_source", return_value=SOURCE),
              patch.object(status, "snapshot", return_value=self.state()),
              patch("sys.argv", ["status.py", *args]),
              patch("sys.stdout", new_callable=io.StringIO) as out):
            status.main()
            return out.getvalue()

    def test_repair_status_keeps_verdict_gaps_from_the_latest_failed_check_only(self):
        self.add(start(), link())
        missing = [
            {"phase": "browser chromium", "shard": "chromium-2-3", "reason": "missing artifact"},
            {"phase": "engine-macos", "shard": None, "reason": "not recorded"},
        ]
        old_failure = {"suite": "engine", "name": "first failure"}
        new_failure = {"suite": "scripts", "name": "second failure"}
        self.ops.read.return_value = {"verdict": "fail", "summary": "Failed: engine.",
                                      "failures": [old_failure], "failed_phases": ["engine"],
                                      "no_verdict": missing}
        self.fire()
        first = self.state().red
        self.assertEqual(first["no_verdict"], missing)
        self.assertEqual(first["failed_phases"], ["engine"])
        text = self.render_status()
        self.assertIn("\n- engine first failure\nNo verdict: chromium-2-3 (missing artifact)\n", text)
        self.assertIn("\nNo verdict: engine-macos (not recorded)\n", text)

        self.add(start("follow-up", B, C),
                 event("FactoryMainCheckRunLinked", check_id="follow-up", branch=BRANCH, run_url=URL))
        self.ops.read.return_value = {"verdict": "fail", "summary": "Failed: scripts.",
                                      "failures": [new_failure], "failed_phases": ["scripts"],
                                      "no_verdict": []}
        self.fire()
        current = json.loads(self.render_status("--json"))["repair"]["finding"]
        self.assertEqual(current["fix_thread_id"], first["fix_thread_id"])
        self.assertEqual(current["failures"], [old_failure, new_failure])
        self.assertEqual(current["failed_phases"], ["scripts"])
        self.assertEqual(current["no_verdict"], [])
        self.assertNotIn("No verdict:", self.render_status())

    def test_old_failed_event_preserves_unrecorded_fields_in_status(self):
        self.add(start(), link(), failure())
        self.assertIn("retry", self.render_status())
        self.assertNotIn("No verdict:", self.render_status())
        current = json.loads(self.render_status("--json"))["repair"]["finding"]
        self.assertNotIn("no_verdict", current)
        self.assertNotIn("failed_phases", current)

    def test_repair_prompt_does_not_ask_to_fix_missing_verdicts(self):
        self.add(start(), link(), failure())
        ops = controller.Operations(SOURCE, "source", "dev", self.state_dir)
        with patch.object(controller, "command") as command:
            ops.spawn(FIX, self.state())
        self.assertIn("Shards under `no_verdict` tested nothing and are not failures to fix.",
                      command.call_args.args[-1])

    def test_abandoned_event_keeps_shard_evidence_without_opening_a_repair(self):
        self.add(start(), link())
        missing = [{"phase": "browser chromium", "shard": "chromium-2-3", "reason": "missing artifact"}]
        self.ops.read.return_value = {"verdict": "no-verdict", "summary": "No verdict: chromium-2-3.",
                                      "failed_phases": [], "no_verdict": missing}
        self.fire()
        result = next(row["payload"] for row in self.events
                      if row["event_type"] == "FactoryMainCheckAbandoned")
        self.assertEqual(result["no_verdict"], missing)
        self.assertNotIn("fix_thread_id", result)
        self.assertIsNone(self.state().red)
        self.assertIn("\nNo verdict: chromium-2-3 (missing artifact)\n", self.render_status())
        self.ops.spawn.assert_not_called()

    def test_no_verdict_does_not_open_a_repair(self):
        self.add(start(), link())
        self.ops.read.return_value = {"verdict": "unavailable", "summary": "Artifacts expired."}
        self.fire()
        self.assertEqual(self.state().last["reason"], "Artifacts expired.")
        self.ops.spawn.assert_not_called()
        self.ops.cleanup.assert_called_once_with(BRANCH)

    def test_delegated_tick_settles_in_flight_check_without_dispatch_or_repair(self):
        self.add(start(), link(), failure(),
                 event("FactoryMainCheckBranchDeleted", check_id=CHECK, branch=BRANCH),
                 event("ThreadArchived", thread_id=FIX),
                 start("follow-up", B, C),
                 event("FactoryMainCheckRunLinked", check_id="follow-up", branch=BRANCH, run_url=URL),
                 landing(C, D))
        self.ops.read.return_value = {"verdict": "fail", "summary": "Failed: engine."}
        self.fire(auto_apply=True, allow_dispatch=False)
        state = self.state()
        self.assertIsNone(state.running)
        self.assertEqual(state.last["verdict"], "Failed")
        self.assertEqual(state.branches, {})
        self.ops.cleanup.assert_called_once_with(BRANCH)
        self.ops.dispatch.assert_not_called()
        self.ops.spawn.assert_not_called()
        self.ops.arm_apply.assert_not_called()
        self.assertFalse(any(row["event_type"] == "FactoryMainCheckRepairStarted"
                             for row in self.events))

    def test_result_events_record_the_commit_range(self):
        cases = [
            ({"verdict": "pass"}, "FactoryMainCheckPassed"),
            ({"verdict": "fail", "summary": "Failed: engine."}, "FactoryMainCheckFailed"),
            ({"verdict": "unavailable", "summary": "Artifacts expired."}, "FactoryMainCheckAbandoned"),
        ]
        for report, event_type in cases:
            with self.subTest(event_type=event_type):
                self.events = []
                self.add(start(from_sha=A, to_sha=B), link())
                self.ops.read.return_value = report
                self.fire()
                result = next(row["payload"] for row in self.events
                              if row["event_type"] == event_type)
                self.assertEqual(result["from_sha"], A)
                self.assertEqual(result["to_sha"], B)
                self.assertNotIn("failed_phases", result)
                self.assertNotIn("no_verdict", result)


class MainEntryTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.config = self.root / "config.json"
        self.config.write_text(json.dumps({"github_account": "factory", "repository": "source"}))
        self.state_dir = self.root / "state"
        self.checkout = Path(controller.__file__).resolve().parents[2]

    def test_delegated_workspace_does_not_dispatch_or_pass_check(self):
        def fake_command(*args):
            if args == ("lucidos", "repositories", "list"):
                return json.dumps([{"name": "source", "path": str(self.checkout)}])
            if args == ("lucidos", "landing", "setting"):
                return "another-host"
            raise AssertionError(args)

        idle_state = fold([landing(A, B)], SOURCE, {A, B}, B)
        ops = Mock(work_dir=self.state_dir)
        ops.snapshot.return_value = idle_state

        with patch.dict("os.environ", {"LUCIDOS_WORKSPACE": str(self.root / "ws")}), \
                patch.object(controller, "command", side_effect=fake_command), \
                patch.object(controller, "Operations", return_value=ops), \
                patch("sys.stdout", new_callable=io.StringIO) as out:
            controller.main(["--config", str(self.config), "--state-dir", str(self.state_dir)])
            ops.dispatch.assert_not_called()
            ops.spawn.assert_not_called()
            ops.read.assert_not_called()
            self.assertIn("another host", out.getvalue())

            with self.assertRaisesRegex(OperationError, "another host"):
                controller.main(["--config", str(self.config), "--check"])

    def test_delegated_workspace_settles_in_flight_check(self):
        def fake_command(*args):
            if args == ("lucidos", "repositories", "list"):
                return json.dumps([{"name": "source", "path": str(self.checkout)}])
            if args == ("lucidos", "landing", "setting"):
                return "another-host"
            raise AssertionError(args)

        events = [start(), link(), landing(B, C)]
        ops = Mock(work_dir=self.state_dir)
        ops.read.return_value = {"verdict": "pass"}
        ops.snapshot.side_effect = lambda: fold(events, SOURCE, {A, B, C}, C)
        ops.emit.side_effect = lambda kind, **payload: events.append(event(kind, **payload))

        with patch.dict("os.environ", {"LUCIDOS_WORKSPACE": str(self.root / "ws")}), \
                patch.object(controller, "command", side_effect=fake_command), \
                patch.object(controller, "Operations", return_value=ops):
            controller.main(["--config", str(self.config), "--state-dir", str(self.state_dir)])

        state = fold(events, SOURCE, {A, B, C}, C)
        self.assertIsNone(state.running)
        self.assertEqual(state.last["verdict"], "Passed")
        self.assertEqual(state.branches, {})
        ops.cleanup.assert_called_once_with(BRANCH)
        ops.dispatch.assert_not_called()
        ops.spawn.assert_not_called()

    def test_check_mode_verifies_restore_bounded_event_query_even_with_unrelated_trigger_event(self):
        seen = []

        def fake_command(*args):
            seen.append(args)
            if args == ("lucidos", "repositories", "list"):
                return json.dumps([{"name": "source", "path": str(self.checkout)}])
            if args == ("lucidos", "landing", "setting"):
                return "here"
            if args[:4] == ("lucidos", "events", "query", "--after-restore"):
                return json.dumps({"restore_boundary_sequence": None, "events": []})
            raise AssertionError(args)

        with patch.dict("os.environ", {"TRIGGER_EVENT_TYPE": "UnrelatedEvent"}), \
                patch.object(controller, "command", side_effect=fake_command), \
                patch.object(controller, "Operations") as ops_cls:
            controller.main(["--config", str(self.config), "--check"])
            ops_cls.assert_not_called()
            self.assertTrue(any(args[:4] == ("lucidos", "events", "query", "--after-restore")
                                for args in seen))
