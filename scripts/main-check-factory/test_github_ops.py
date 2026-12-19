import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


SCRIPTS = Path(__file__).resolve().parents[1]
BRANCH = "e2e/20260101-120000-abcd"
SOURCE_COMMIT = "a" * 40


class GitHubOperationsTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        scripts = self.root / "scripts"
        shutil.copytree(SCRIPTS / "lib", scripts / "lib")
        (scripts / "main-check-factory").mkdir()
        self.helper = scripts / "main-check-factory/github-ops.sh"
        shutil.copyfile(SCRIPTS / "main-check-factory/github-ops.sh", self.helper)
        self.output = self.root / "output"
        self.output.mkdir()
        self.env = {**os.environ, "PATH": f"{self.root}:{os.environ['PATH']}",
                    "GH_ACCOUNT_GITHUB_COM": "fixture", "GH_TOKEN": "ignore-me",
                    "LUCIDOS_E2E_TIMINGS_LOG": str(self.root / "timings.jsonl"),
                    "FIXTURE_ROOT": str(self.root)}
        workflow = subprocess.check_output(
            ["bash", str(scripts / "lib/main-check-read-run.sh"), "--workflow"], env=self.env,
        )
        workflow = json.loads(workflow)
        run = {
            "head_branch": BRANCH, "path": workflow["path"], "event": "push",
            "repository": {"full_name": workflow["repo"]},
            "head_repository": {"full_name": workflow["repo"]},
            "status": "completed", "conclusion": "success", "run_attempt": 1,
        }
        self.env["FIXTURE_RUN"] = json.dumps(run)
        self.mirror = workflow["repo"]
        self.url = workflow["run_base"] + "42"
        self.stub_github()
        for name, definitions in {
            "e2e.sh": 'ts_coverage_map_path() { printf "%s\\n" "$FIXTURE_ROOT/map.json"; }\n',
            "release_tree.sh": '''
release_mirror_ls_remote() { printf '%s\\n' "${FIXTURE_REMOTE_REF:-}"; }
release_tree_delete_ref() { printf '%s\\n' "$3" >>"$FIXTURE_ROOT/deleted"; }
''',
        }.items():
            with (scripts / "lib" / name).open("a") as library:
                library.write(definitions)

    def stub_github(self):
        gh = self.root / "gh"
        gh.write_text("""#!/bin/bash
set -eu
case "$1:$2" in
    auth:token)
        test "$*" = 'auth token -h github.com -u fixture'
        echo fixture-token
        ;;
    api:*)
        test "$GH_TOKEN" = fixture-token
        if [[ "${FIXTURE_API_FAIL:-}" ]]; then
            echo 'https://example.invalid/?sig=fixture-body-secret'
            echo "gh: https://example.invalid/?sig=fixture-secret $GH_TOKEN $FIXTURE_API_FAIL" >&2
            exit 1
        fi
        case "$2" in
            */jobs) echo '[{"jobs":[]}]' ;;
            */artifacts) echo "${FIXTURE_ARTIFACTS:-}" ;;
            */actions/workflows/*) echo active ;;
            *)
                if [[ "$#" == 2 ]]; then
                    echo "$FIXTURE_RUN"
                elif [[ "$4" == '.permissions.push' ]]; then
                    echo true
                else
                    printf 'completed\\t%s\\n' "${FIXTURE_LATEST_ATTEMPT:-1}"
                fi
                ;;
        esac
        ;;
    run:list)
        test "$GH_TOKEN" = fixture-token
        echo 'https://example.invalid/?sig=fixture-body-secret'
        echo "gh: https://example.invalid/?sig=fixture-secret $GH_TOKEN" >&2
        exit 1
        ;;
    run:download)
        test "$GH_TOKEN" = fixture-token
        if [[ "${FIXTURE_DOWNLOAD_FAIL:-}" ]]; then
            echo 'https://example.invalid/?sig=fixture-secret' >&2
            exit 1
        fi
        mkdir -p "$7/e2e-plan" "$7/e2e-out-engine" "$7/e2e-out-browser/coverage"
        printf 'engine engine - 1 1\\nbrowser browser chromium 1 1\\n' >"$7/e2e-plan/entries"
        printf '0\\n' >"$7/e2e-out-engine/engine.rc"
        : >"$7/e2e-out-engine/engine.log"
        printf '0\\n' >"$7/e2e-out-browser/browser.rc"
        printf 'Running 1 test using 1 worker\\n  1 passed\\n' >"$7/e2e-out-browser/browser.log"
        echo '{"spec":"file.spec.ts","files":["view.ts"]}' >"$7/e2e-out-browser/coverage/spec.json"
        ;;
    *) exit 1 ;;
esac
""")
        gh.chmod(0o700)

    def invoke(self, *args, **env):
        return subprocess.run(["bash", str(self.helper), *args], cwd=self.root,
                              capture_output=True, text=True, env={**self.env, **env})

    def settle(self, **env):
        return self.invoke("settle", self.url, BRANCH, str(self.output), SOURCE_COMMIT, **env)

    def test_api_failures_report_only_safe_diagnostics(self):
        for failure, hint in (("(HTTP 503)", " (HTTP 503)"), ("unknown failure", "")):
            with self.subTest(failure=failure):
                result = self.settle(FIXTURE_API_FAIL=failure)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, "")
                self.assertEqual(
                    result.stderr, f"Main check reader could not read workflow run metadata{hint}.\n",
                )

        result = self.invoke("lookup", BRANCH, FIXTURE_API_FAIL="(HTTP 503)")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "")
        self.assertEqual(result.stderr, "Could not look up the reserved GitHub run.\n")

    def test_preflight_checks_the_actual_mirror_push_destination(self):
        def git(*args):
            subprocess.run(["git", *args], cwd=self.root, check=True)

        git("init", "-q", "-b", "main")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.com",
            "commit", "-qm", "fixture", "--allow-empty")
        git("remote", "add", "lucidos", f"https://github.com/{self.mirror}.git")
        git("config", "remote.lucidos.pushurl", "release-tree-push-only::refused")
        git("config", "release-tree.lucidos.pushurl", "git@github.com:example-org/wrong-repo.git")
        wrong = self.invoke("preflight", str(self.root))
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn("does not push to", wrong.stderr)
        git("config", "release-tree.lucidos.pushurl", f"git@github.com:{self.mirror}.git")
        real_git = shutil.which("git")
        stub_git = self.root / "git"
        stub_git.write_text("""#!/bin/bash
set -eu
if [[ "${3:-}" == push ]]; then
    test "$GIT_TERMINAL_PROMPT" = 0
    test "${4:-}" = --dry-run
    test "${5:-}" = --no-verify
    printf '%s\\n' "$6" >>"$FIXTURE_ROOT/push-probes"
    test "${FIXTURE_PUSH_ALLOWED:-}" = 1
else
    exec "$REAL_GIT" "$@"
fi
""")
        stub_git.chmod(0o700)
        self.env["REAL_GIT"] = real_git
        denied = self.invoke("preflight", str(self.root))
        self.assertNotEqual(denied.returncode, 0)
        self.assertIn("Git could not authenticate a push", denied.stderr)
        self.assertEqual((self.root / "push-probes").read_text().strip(),
                         f"git@github.com:{self.mirror}.git")
        self.env["FIXTURE_PUSH_ALLOWED"] = "1"
        ready = self.invoke("preflight", str(self.root))
        self.assertEqual(ready.returncode, 0, ready.stderr)
        git("config", "url.git@github.com:example-org/wrong-repo.git.pushInsteadOf",
            f"git@github.com:{self.mirror}.git")
        rewritten = self.invoke("preflight", str(self.root))
        self.assertNotEqual(rewritten.returncode, 0)
        self.assertIn("does not push to", rewritten.stderr)

    def test_settlement_writes_coverage_and_only_one_timing_row(self):
        for _ in range(2):
            result = self.settle()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('"verdict": "pass"', result.stdout)
        coverage = json.loads((self.root / "map.json").read_text())
        self.assertEqual(coverage["commit"], SOURCE_COMMIT)
        self.assertEqual(coverage["specs"], {"file.spec.ts": ["view.ts"]})
        records = (self.root / "timings.jsonl").read_text().splitlines()
        self.assertEqual(len(records), 1)
        self.assertEqual(json.loads(records[0])["run"], self.url)

    def test_new_attempt_and_retry_do_not_record_settlement(self):
        changed = self.settle(FIXTURE_LATEST_ATTEMPT="2")
        self.assertNotEqual(changed.returncode, 0)
        retry = self.settle(FIXTURE_DOWNLOAD_FAIL="1", FIXTURE_ARTIFACTS="42")
        self.assertEqual(retry.returncode, 0, retry.stderr)
        self.assertEqual(retry.stdout.strip(), "main-check artifact download retry")
        self.assertNotIn("fixture-secret", retry.stderr)
        self.assertFalse((self.root / "timings.jsonl").exists())

    def test_cleanup_deletes_only_an_existing_disposable_branch(self):
        missing = self.invoke("cleanup", BRANCH)
        self.assertEqual(missing.returncode, 0, missing.stderr)
        self.assertFalse((self.root / "deleted").exists())
        illegal = self.invoke("cleanup", "main", FIXTURE_REMOTE_REF="exists")
        self.assertNotEqual(illegal.returncode, 0)
        self.assertFalse((self.root / "deleted").exists())
        existing = self.invoke("cleanup", BRANCH, FIXTURE_REMOTE_REF="exists")
        self.assertEqual(existing.returncode, 0, existing.stderr)
        self.assertEqual((self.root / "deleted").read_text().strip(), f"refs/heads/{BRANCH}")

    def test_missing_account_refuses_before_contacting_github(self):
        missing = self.settle(GH_ACCOUNT_GITHUB_COM="")
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("Set github_account", missing.stderr)
