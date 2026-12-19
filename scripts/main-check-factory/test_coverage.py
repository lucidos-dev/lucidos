import json
import sys
import tempfile
import unittest
from pathlib import Path
from subprocess import CompletedProcess, TimeoutExpired
from unittest.mock import patch

import controller
import coverage as probe


class CoverageTests(unittest.TestCase):
    def start(self, context):
        self.addCleanup(context.__exit__, None, None, None)
        return context.__enter__()

    def setUp(self):
        workspace = self.start(tempfile.TemporaryDirectory())
        self.start(patch.dict("os.environ", {"LUCIDOS_WORKSPACE": workspace}))
        self.config = probe.config_path()
        self.config.parent.mkdir(parents=True)
        self.config.write_text(json.dumps({"github_account": "factory", "repository": "source"}))
        self.run_script = self.config.parent / "scripts/run.sh"
        self.run_script.parent.mkdir()
        self.run_script.touch()
        self.source = Path(workspace).resolve() / "source"
        self.factory = self.source / "scripts/main-check-factory"
        self.factory.mkdir(parents=True)
        (self.factory / "controller.py").touch()
        (self.factory / "github-ops.sh").touch()
        self.trigger = {
            "slug": "factory-main-check", "paused": False,
            "standing_instruction": True, "next_runs": ["scheduled"],
            "run": {"type": "script", "path": "triggers/factory-main-check/scripts/run.sh"},
        }
        self.triggers = [self.trigger]
        self.landing_setting = "here"
        self.controller_check_result = CompletedProcess([], 0)
        self.preflight_result = CompletedProcess([], 0)
        self.commands = self.start(patch.object(probe, "command", side_effect=self.command))
        self.start(patch.object(controller, "command", self.commands))
        self.subprocesses = []
        self.run_mock = self.start(patch.object(probe.subprocess, "run", side_effect=self.run_subprocess))

    def run_subprocess(self, args, **kwargs):
        self.subprocesses.append((args, kwargs))
        if args[0] == sys.executable:
            if isinstance(self.controller_check_result, BaseException):
                raise self.controller_check_result
            return self.controller_check_result
        if isinstance(self.preflight_result, BaseException):
            raise self.preflight_result
        return self.preflight_result

    def command(self, *args):
        if args[:2] == ("git", "rev-parse"):
            return "/source/.git"
        if args[:3] == ("git", "-C", str(self.source)):
            return "/source/.git"
        if args == ("lucidos", "repositories", "list"):
            return json.dumps([{"name": "source", "path": str(self.source)}])
        if args == ("lucidos", "triggers", "list"):
            return json.dumps({"triggers": self.triggers})
        if args == ("lucidos", "landing", "setting"):
            return self.landing_setting
        raise AssertionError(args)

    def test_factory_owner_requires_controller_check_and_named_preflight(self):
        self.assertEqual(probe.coverage(), "here")
        self.assertEqual(len(self.subprocesses), 2)
        check_args, check_kwargs = self.subprocesses[0]
        self.assertEqual(check_args, [
            sys.executable, str(self.factory / "controller.py"),
            "--config", str(self.config), "--check",
        ])
        self.assertEqual(check_kwargs["cwd"], self.source)
        preflight_args, preflight_kwargs = self.subprocesses[1]
        self.assertEqual(preflight_args[1], str(self.factory / "github-ops.sh"))
        self.assertEqual(preflight_kwargs["env"]["GH_ACCOUNT_GITHUB_COM"], "factory")
        self.preflight_result = CompletedProcess([], 1)
        self.assertEqual(probe.coverage(), "off")

    def test_follower_uses_landing_designation_without_running_local_checks(self):
        self.landing_setting = "another-host"
        self.assertEqual(probe.coverage(), "another-host")
        self.run_mock.assert_not_called()

    def test_landing_setting_error_keeps_full_coverage(self):
        self.commands.side_effect = lambda *args: (
            (_ for _ in ()).throw(probe.OperationError("engine down"))
            if args == ("lucidos", "landing", "setting") else self.command(*args)
        )
        self.assertEqual(probe.coverage(), "off")
        self.run_mock.assert_not_called()

    def test_incompatible_registered_controller_keeps_full_coverage(self):
        self.controller_check_result = CompletedProcess([], 2)
        self.assertEqual(probe.coverage(), "off")
        self.assertEqual(len(self.subprocesses), 1)

    def test_controller_check_timeout_keeps_full_coverage(self):
        self.controller_check_result = TimeoutExpired("controller.py", 20)
        self.assertEqual(probe.coverage(), "off")
        self.assertEqual(len(self.subprocesses), 1)

    def test_trigger_without_engine_authorization_keeps_full_coverage(self):
        self.trigger["standing_instruction"] = False
        self.assertEqual(probe.coverage(), "off")
        del self.trigger["standing_instruction"]
        self.assertEqual(probe.coverage(), "off")
        self.run_mock.assert_not_called()

    def test_trigger_must_be_unique_unpaused_and_scheduled_with_the_expected_script(self):
        for replacement in (
            {"paused": True}, {"next_runs": []},
            {"run": {"type": "script", "path": "scripts/other.sh"}},
            {"run": {"type": "intent", "intent": "check main"}},
        ):
            with self.subTest(replacement=replacement):
                self.triggers = [{**self.trigger, **replacement}]
                self.assertEqual(probe.coverage(), "off")
        self.triggers = [self.trigger, self.trigger.copy()]
        self.assertEqual(probe.coverage(), "off")
        self.run_mock.assert_not_called()

    def test_missing_script_keeps_full_coverage(self):
        self.run_script.unlink()
        self.assertEqual(probe.coverage(), "off")
        self.run_mock.assert_not_called()

    def test_source_without_factory_controller_keeps_full_coverage(self):
        (self.factory / "controller.py").unlink()
        self.assertEqual(probe.coverage(), "off")
        self.run_mock.assert_not_called()

    def test_another_checkout_keeps_full_coverage(self):
        self.commands.side_effect = lambda *args: (
            "/elsewhere/.git" if args[:2] == ("git", "rev-parse") else self.command(*args)
        )
        self.assertEqual(probe.coverage(), "off")
        self.run_mock.assert_not_called()
