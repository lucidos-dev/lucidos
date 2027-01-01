import json
import os
import shutil
import subprocess
import sys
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
        shutil.copytree(SCRIPTS / "main-check-factory", scripts / "main-check-factory",
                        ignore=shutil.ignore_patterns("__pycache__"))
        self.helper = scripts / "main-check-factory/github-ops.sh"
        shutil.copy2(SCRIPTS / "e2e-github.sh", scripts / "e2e-github.sh")
        self.output = self.root / "output"
        self.output.mkdir()
        self.env = {**os.environ, "PATH": f"{self.root}:{os.environ['PATH']}",
                    "GH_ACCOUNT_GITHUB_COM": "fixture", "GH_TOKEN": "ignore-me",
                    "LUCIDOS_E2E_TIMINGS_LOG": str(self.root / "timings.jsonl"),
                    "FIXTURE_ROOT": str(self.root), "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_CONFIG_GLOBAL": os.devnull, "PYTHONDONTWRITEBYTECODE": "1"}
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
        self.stub_git()
        for name, definitions in {
            "e2e_github.sh": '''
            e2e_github_split_specs() { echo 'remote fixture.spec.ts'; }
            e2e_github_find_run() { echo 42; }
            ''',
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
        if [[ "${FIXTURE_TOKEN_FAIL:-}" ]]; then
            echo fixture-token-error-secret >&2
            exit 1
        fi
        echo fixture-token
        ;;
    api:*)
        test "$GH_TOKEN" = fixture-token
        test "${GH_HOST:-github.com}" = github.com || [[ " $* " == *" --hostname github.com "* ]]
        if [[ "${3:-}" == --include ]]; then
            echo "$2" >>"$FIXTURE_ROOT/api-reads"
            report=200
            if [[ "$2" == *"${FIXTURE_FAIL_ENDPOINT:-}" ]]; then
                report=${FIXTURE_HTTP_STATUS:-200}
            fi
            if [[ "$report" != network ]]; then
                printf 'HTTP/2.0 %s Fixture\\r\\n' "$report"
                printf 'X-Ratelimit-Remaining: %s\\r\\n' "${FIXTURE_RATE_REMAINING:-1}"
                if [[ -n "${FIXTURE_RETRY_AFTER:-}" ]]; then
                    printf 'Retry-After: %s\\r\\n' "$FIXTURE_RETRY_AFTER"
                fi
                printf '\\r\\n'
            fi
            if [[ "$report" != 200 ]]; then
                printf '{"message":"%s"}\\n' "${FIXTURE_ERROR_MESSAGE:-fixture-body-secret}"
                echo 'gh: fixture-secret' >&2
                exit 1
            fi
            case "$2" in
                */actions/workflows/*.yml) printf '{"state":"%s"}\\n' "${FIXTURE_WORKFLOW_STATE:-active}" ;;
                */actions/workflows/*.yml/runs\\?per_page=1)
                    runs='{"workflow_runs":[]}'
                    echo "${FIXTURE_RUN_LIST:-$runs}"
                    ;;
                */rulesets\\?includes_parents=true)
                    test "${!#}" = --paginate
                    echo "${FIXTURE_RULE_LIST-[]}"
                    if [[ -n "${FIXTURE_RULE_PAGE_TWO:-}" ]]; then
                        report=${FIXTURE_RULE_PAGE_STATUS:-200}
                        printf 'HTTP/2.0 %s Fixture\\r\\n\\r\\n%s\\n' "$report" "$FIXTURE_RULE_PAGE_TWO"
                        test "$report" = 200 || exit 1
                    fi
                    ;;
                */rulesets/7) echo "${FIXTURE_RULE_DETAIL:-null}" ;;
                *) echo '{"permissions":{"pull":true,"push":false}}' ;;
            esac
            exit 0
        fi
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
                else
                    printf 'completed\\t%s\\n' "${FIXTURE_LATEST_ATTEMPT:-1}"
                fi
                ;;
        esac
        ;;
    run:list)
        test "$GH_TOKEN" = fixture-token
        test "${GH_HOST:-github.com}" = github.com
        if [[ -n "${FIXTURE_LOOKUP_ID:-}" ]]; then
            echo "$FIXTURE_LOOKUP_ID"
            exit 0
        fi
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
        mkdir -p "$7/e2e-out-engine"
        test -z "${FIXTURE_PLAN_MISSING:-}" || exit 0
        mkdir -p "$7/e2e-plan" "$7/e2e-out-browser/coverage"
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

    def stub_git(self):
        self.env["REAL_GIT"] = shutil.which("git")
        stub = self.root / "git"
        stub.write_text("""#!/bin/bash
set -eu
case "${3:-}" in
    push)
        test "$GIT_TERMINAL_PROMPT" = 0
        if [[ "${4:-}" == --dry-run ]]; then
            test "${5:-}" = --no-verify
            printf 'dry-run %s %s\\n' "$6" "${GH_TOKEN:-unset}" >>"$FIXTURE_ROOT/push-probes"
        else
            printf 'dispatch %s %s\\n' "$4" "${GH_TOKEN:-unset}" >>"$FIXTURE_ROOT/push-probes"
        fi
        test "${FIXTURE_PUSH_ALLOWED:-}" = 1
        ;;
    ls-remote) : ;;
    *)
        test "$1" != push
        exec "$REAL_GIT" "$@"
        ;;
esac
""")
        stub.chmod(0o700)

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

    def git(self, *args):
        subprocess.run([self.env["REAL_GIT"], *args], cwd=self.root, check=True, env=self.env)

    def prepare_preflight(self):
        self.git("init", "-q", "-b", "main")
        self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.com",
                 "commit", "-qm", "fixture", "--allow-empty")
        self.git("remote", "add", "lucidos", f"https://github.com/{self.mirror}.git")

        (self.root / "WORKSPACES.md").write_text("""<!-- BEGIN private-data-denylist -->
fixture-denied-token
<!-- END private-data-denylist -->
<!-- BEGIN private-data-exceptions -->
<!-- END private-data-exceptions -->
""")

    def test_private_data_refusal_at_either_scan_is_safe_and_never_pushes(self):
        self.prepare_preflight()
        (self.root / "example.txt").write_text("fixture-denied-token")
        self.git("add", "example.txt")
        self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.com",
                 "commit", "-qm", "guard fixture")
        for stage in ("build", "mirror"):
            with self.subTest(stage=stage):
                if stage == "mirror":
                    # Supply the same rejected tree directly to the second scan.
                    with (self.root / "scripts/lib/e2e_github.sh").open("a") as library:
                        library.write('e2e_github_build_commit() { git -C "$1" rev-parse HEAD; }\n')
                result = self.invoke("dispatch", "HEAD", BRANCH)
                self.assertFalse((self.root / "push-probes").exists())
                self.assertNotIn("fixture-denied-token", result.stdout + result.stderr)
                self.assertEqual((result.returncode, result.stdout.strip()), (0, "refused:private-data"))

    def test_token_refusal_does_not_wait_for_run_or_leak_diagnostics(self):
        self.prepare_preflight()
        result = self.invoke("dispatch", "HEAD", BRANCH, FIXTURE_TOKEN_FAIL="1")
        self.assertFalse((self.root / "push-probes").exists())
        self.assertEqual((result.returncode, result.stdout.strip(), result.stderr),
                         (0, "refused:preflight", ""))

    def test_push_error_remains_uncertain(self):
        self.prepare_preflight()
        result = self.invoke("dispatch", "HEAD", BRANCH)
        self.assertTrue((self.root / "push-probes").exists(), result.stderr)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertNotIn("fixture-token", result.stderr)

    def assert_refused(self, result, reason):
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertEqual(result.stderr.splitlines()[:1], [f"reason: {reason}"])
        self.assertNotIn("secret", result.stderr)
        self.assertNotIn("fixture-token", result.stderr)

    def test_preflight_classifies_api_and_token_failures(self):
        self.prepare_preflight()
        for status, remaining, body, reason in (
            ("429", "1", "fixture-body-secret", "github-rate-limited"),
            ("403", "1", "API rate limit exceeded: fixture-secret", "github-rate-limited"),
            ("403", "0", "fixture-body-secret", "github-rate-limited"),
            ("401", "1", "fixture-body-secret", "workflow-access-denied"),
            ("403", "1", "fixture-body-secret", "workflow-access-denied"),
            ("404", "1", "fixture-body-secret", "workflow-access-denied"),
            ("503", "0", "fixture-body-secret", "github-api-unavailable"),
            ("network", "0", "fixture-body-secret", "github-api-unavailable"),
        ):
            with self.subTest(status=status, remaining=remaining, body=body):
                result = self.invoke("preflight", FIXTURE_HTTP_STATUS=status,
                                     FIXTURE_RATE_REMAINING=remaining, FIXTURE_ERROR_MESSAGE=body)
                self.assert_refused(result, reason)
        for env in ({"FIXTURE_RETRY_AFTER": "60"},
                    {"FIXTURE_ERROR_MESSAGE": "You have exceeded a secondary rate limit."}):
            with self.subTest(env=env):
                self.assert_refused(self.invoke("preflight", FIXTURE_HTTP_STATUS="403", **env),
                                    "github-rate-limited")
        self.assertTrue((self.root / "api-reads").is_file())
        (self.root / "api-reads").unlink()
        self.assert_refused(self.invoke("preflight", FIXTURE_TOKEN_FAIL="1"), "github-token-unavailable")
        self.assert_refused(self.invoke("preflight", GH_ACCOUNT_GITHUB_COM=""), "github-token-unavailable")
        self.assertFalse((self.root / "api-reads").exists())

    def test_preflight_requires_github_prerequisites_and_an_active_workflow(self):
        self.prepare_preflight()
        self.assert_refused(self.invoke("preflight", FIXTURE_WORKFLOW_STATE="disabled_manually"),
                            "workflow-inactive")
        self.assert_refused(self.invoke("preflight", FIXTURE_RUN_LIST='{"workflow_runs":null}'),
                            "runs-unreadable")
        self.assert_refused(self.invoke("preflight", FIXTURE_FAIL_ENDPOINT="/runs?per_page=1",
                                        FIXTURE_HTTP_STATUS="403"), "workflow-access-denied")
        self.git("remote", "remove", "lucidos")
        self.assert_refused(self.invoke("preflight"), "github-unavailable")

    def test_preflight_checks_the_actual_mirror_push_destination(self):
        self.prepare_preflight()
        self.git("config", "remote.lucidos.pushurl", "release-tree-push-only::refused")
        self.git("config", "release-tree.lucidos.pushurl", "git@github.com:example-org/wrong-repo.git")
        wrong = self.invoke("preflight", str(self.root))
        self.assert_refused(wrong, "mirror-destination-mismatch")
        self.git("config", "release-tree.lucidos.pushurl", f"git@github.com:{self.mirror}.git")
        denied = self.invoke("preflight", str(self.root))
        self.assert_refused(denied, "git-push-refused")
        self.assertEqual((self.root / "push-probes").read_text().strip(),
                         f"dry-run git@github.com:{self.mirror}.git fixture-token")
        self.env["FIXTURE_PUSH_ALLOWED"] = "1"
        ready = self.invoke("preflight", str(self.root))
        self.assertEqual(ready.returncode, 0, ready.stderr)
        self.git("config", "url.git@github.com:example-org/wrong-repo.git.pushInsteadOf",
                 f"git@github.com:{self.mirror}.git")
        rewritten = self.invoke("preflight", str(self.root))
        self.assert_refused(rewritten, "mirror-destination-mismatch")

    def test_factory_uses_the_public_mirror_host_despite_the_workspace_default(self):
        self.prepare_preflight()
        env = {"GH_HOST": "github.example.invalid"}
        self.assertEqual(self.invoke("preflight", FIXTURE_PUSH_ALLOWED="1", **env).stdout, "verified\n")
        self.assertEqual(self.invoke("lookup", BRANCH, FIXTURE_LOOKUP_ID="42", **env).stdout, f"{self.url}\n")
        settled = self.settle(**env)
        self.assertEqual(settled.returncode, 0, settled.stderr)

    def test_preflight_and_dispatch_use_the_configured_https_credentials(self):
        self.prepare_preflight()
        self.assert_refused(self.invoke("preflight"), "git-push-refused")
        self.env["FIXTURE_PUSH_ALLOWED"] = "1"
        self.assertEqual(self.invoke("preflight").stdout, "verified\n")
        dispatch = self.invoke("dispatch", "HEAD", BRANCH)
        self.assertEqual(dispatch.returncode, 0, dispatch.stderr)
        self.assertEqual(dispatch.stdout.strip(), self.url)
        self.assertEqual((self.root / "push-probes").read_text().splitlines(), [
            f"dry-run https://github.com/{self.mirror}.git fixture-token",
            f"dry-run https://github.com/{self.mirror}.git fixture-token",
            f"dispatch https://github.com/{self.mirror}.git fixture-token",
        ])
        self.assertNotIn(f"repos/{self.mirror}\n", (self.root / "api-reads").read_text())

    def ruleset(self, include, *, extra_conditions=None, target="branch"):
        summary = {"id": 7, "enforcement": "active", "target": target}
        detail = {**summary, "rules": [{"type": "creation"}], "conditions": {
            "ref_name": {"include": include, "exclude": []}, **(extra_conditions or {}),
        }}
        return {"FIXTURE_RULE_LIST": json.dumps([summary]), "FIXTURE_RULE_DETAIL": json.dumps(detail)}

    def test_preflight_requires_that_rulesets_exclude_all_dispatch_refs(self):
        self.prepare_preflight()
        for pattern in ("refs/heads/e2e/20261223-*", "refs/heads/[e]2e/*", "~DEFAULT_BRANCH", "~ALL"):
            with self.subTest(pattern=pattern):
                self.assert_refused(self.invoke("preflight", **self.ruleset([pattern])),
                                    "branch-rules-restrict")
        self.assert_refused(self.invoke("preflight", **self.ruleset(["refs/heads/main"],
                                        extra_conditions={"future_condition": {}})), "branch-rules-restrict")
        self.assert_refused(self.invoke("preflight", **self.ruleset(["~ALL"], target="push")),
                            "branch-rules-restrict")
        disjoint = self.invoke("preflight", **self.ruleset(["refs/heads/main", "refs/heads/release/*"]),
                               FIXTURE_PUSH_ALLOWED="1")
        self.assertEqual(disjoint.returncode, 0, disjoint.stderr)

    def test_preflight_reads_every_ruleset_page_and_detail(self):
        self.prepare_preflight()
        env = self.ruleset(["refs/heads/e2e/*"])
        env["FIXTURE_RULE_PAGE_TWO"] = env["FIXTURE_RULE_LIST"]
        env["FIXTURE_RULE_LIST"] = "[]"
        self.assert_refused(self.invoke("preflight", **env), "branch-rules-restrict")
        self.assertIn(f"repos/{self.mirror}/rulesets/7", (self.root / "api-reads").read_text().splitlines())
        self.assert_refused(self.invoke("preflight", **env, FIXTURE_RULE_PAGE_STATUS="503"),
                            "github-api-unavailable")
        self.assert_refused(self.invoke("preflight", **env, FIXTURE_HTTP_STATUS="404",
                                        FIXTURE_FAIL_ENDPOINT="/rulesets/7"), "workflow-access-denied")
        env["FIXTURE_RULE_DETAIL"] = "null"
        self.assert_refused(self.invoke("preflight", **env), "branch-rules-restrict")
        env["FIXTURE_RULE_PAGE_TWO"] = "invalid JSON"
        self.assert_refused(self.invoke("preflight", **env), "branch-rules-restrict")
        for first, second in (("", "[]"), ("[]", " "), ("[]\n[]", "[]")):
            with self.subTest(first=first, second=second):
                self.assert_refused(self.invoke("preflight", FIXTURE_RULE_LIST=first,
                                                FIXTURE_RULE_PAGE_TWO=second, FIXTURE_PUSH_ALLOWED="1"),
                                    "branch-rules-restrict")

    def test_linked_worktree_probes_the_registered_source_end_to_end(self):
        self.prepare_preflight()
        workspace = self.root / "workspace"
        trigger_dir = workspace / "data/triggers/factory-main-check"
        (trigger_dir / "scripts").mkdir(parents=True)
        (trigger_dir / "scripts/run.sh").touch()
        (trigger_dir / "config.json").write_text(json.dumps({"repository": "source", "github_account": "fixture"}))
        lucidos = self.root / "lucidos"
        lucidos.write_text("""#!/bin/bash
case "$1:$2" in
    landing:setting) echo here ;;
    repositories:list) printf '[{"name":"source","path":"%s"}]\\n' "$FIXTURE_ROOT" ;;
    triggers:list) echo '{"triggers":[{"slug":"factory-main-check","standing_instruction":true,
        "paused":false,"next_runs":["scheduled"],"run":{"type":"script","path":"triggers/factory-main-check/scripts/run.sh"}}]}' ;;
    events:query) echo '{"restore_boundary_sequence":null,"events":[]}' ;;
    *) exit 1 ;;
esac
""")
        lucidos.chmod(0o700)
        self.git("add", "scripts/main-check-factory")
        self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.com", "commit", "-qm", "register probe")
        linked = self.root / "linked"
        self.git("worktree", "add", "-q", "--detach", str(linked))

        def probe(**env):
            result = subprocess.run([sys.executable, "scripts/main-check-factory/coverage.py", "--json"],
                                    cwd=linked, text=True, capture_output=True, check=True,
                                    env={**self.env, "LUCIDOS_WORKSPACE": str(workspace), **env})
            self.assertEqual(result.stderr, "")
            return json.loads(result.stdout)

        self.assertEqual(probe(FIXTURE_PUSH_ALLOWED="1"), {"mode": "here", "reason": "verified"})
        self.assertEqual(probe(), {"mode": "off", "reason": "git-push-refused"})
        self.helper.write_text("#!/bin/bash\ntrue\n")
        self.assertEqual(probe(), {"mode": "off", "reason": "probe-error"})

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

    def run_with(self, **overrides):
        return json.dumps({**json.loads(self.env["FIXTURE_RUN"]), **overrides})

    def test_unrelated_run_link_is_refused_before_github_access(self):
        self.url = self.url.replace(self.mirror, "example-org/example-repo")
        result = self.settle(FIXTURE_API_FAIL="(HTTP 503)")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "")
        self.assertIn("invalid run link", result.stderr)

    def test_wrong_run_identity_is_refused_even_while_pending(self):
        fork = {"full_name": "example-org/example-repo"}
        for wrong in ({"head_branch": "e2e/other"}, {"repository": fork}, {"head_repository": fork},
                      {"event": "pull_request"}, {"path": ".github/workflows/release.yml"}):
            for status in ("completed", "in_progress"):
                with self.subTest(wrong=wrong, status=status):
                    result = self.settle(FIXTURE_RUN=self.run_with(status=status, **wrong))
                    self.assertEqual(result.returncode, 1)
                    self.assertEqual(result.stdout, "")
                    self.assertIn("could not verify the workflow run identity", result.stderr)

    def test_pending_run_reports_pending_and_records_nothing(self):
        result = self.settle(FIXTURE_RUN=self.run_with(status="in_progress", conclusion=None))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "main-check pending")
        self.assertFalse((self.root / "timings.jsonl").exists())

    def assert_unavailable(self, result, summary):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('"verdict": "unavailable"', result.stdout)
        self.assertIn(summary, result.stdout)

    def test_expired_artifacts_are_unavailable(self):
        result = self.settle(FIXTURE_DOWNLOAD_FAIL="1")
        self.assert_unavailable(result, "No shard artifacts remain")
        self.assertNotIn("fixture-secret", result.stdout + result.stderr)

    def test_download_without_the_shard_plan_is_unavailable(self):
        self.assert_unavailable(self.settle(FIXTURE_PLAN_MISSING="1"), "The shard plan is missing")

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
