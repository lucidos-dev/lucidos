# Software Factory main check

The trigger calls `controller.py` from the registered source checkout. Its
config supplies `repository`, `github_account`, and the optional
`auto_apply_red_fixes` boolean. Keep the account in workspace data. A new config
defaults Standing Apply to false.

Authorize the `factory-main-check` trigger as the workspace owner.
Schedule regular fires to recover missed notifications, lost dispatch replies,
and incomplete downloads.
Subscribe to `ChangeApplied`, `MainFollowed`, `RemoteChangesLanded`, and
`FactoryMainCheckWorkflowCompleted`. A completion notification prompts the
same authenticated GitHub lookup as a scheduled fire. It supplies no run
identity or verdict to the controller.

Use one `--state-dir` for all fires in the workspace. Its lock serializes the
controller. The event stream holds check and verdict state.

The controller reuses a sealed fold checkpoint from the state directory.
A restore, event deletion, masking change, engine restart, or incompatible Git
history can require a replay. Unavailable sequence queries fall back to the
ordinary full replay. Both the controller and status use one Git parent graph
per snapshot.

A start reserves the GitHub branch before pushing. If dispatch loses its
response, the next fire looks for that branch's run.
A confirmed pre-push refusal immediately records an unavailable check with a
safe reason. No remote branch needs cleanup. Factory keeps the unchecked range
queued until main advances after a private-data refusal. For other local setup
errors it can retry the same tip after 15 minutes.

An unresolved Factory reservation expires after 15 minutes. Abandoning it
returns its unchecked range to the queue, where it joins any newer landing.
Settlement still reconciles branches and starts any repair. A later fire
dispatches the queued range.
Settlement can retry for a day. No verdict holds up a landing.
For GitHub lookup and read errors, the first two consecutive failures finish
quietly. The third and later failures alert. The state directory stores the
count for the active check and operation. A successful request clears it.
A request error at the link or settlement deadline alerts on that fire.

A failed phase makes the main check red even when other shards lack verdicts.
A check with only missing verdicts is abandoned and opens no repair thread.
See [ADR 0926](../../docs/adr/0926-main-check-per-phase-verdicts.md).

`status.py --json` reads the check range, findings, and repair owner. On red,
`failed_phases` and `no_verdict` describe the latest failed check. `failures`
keeps the findings accumulated for that repair. A failed phase without a
named test still has a finding.

Shards under `no_verdict` did not deliver a verdict and are not failures to
fix. Plain status lists them separately. Older events may not record either
field.

From a host shell, set `LUCIDOS_WORKSPACE` to the workspace running Software
Factory. Both status and the controller read only events after the last snapshot restore.
They stop if the engine cannot read the restore boundary.

`coverage.py` reports `here` only when an owner-authorized trigger is scheduled
and unpaused, the checkout and scripts match, and the engine and GitHub checks
pass. Every resolved push URL for the release mirror must target the workflow
repository. The workspace's landing setting can instead designate coverage on
`another-host`. Without either, hardening runs the full suites.

Dispatch and the Git dry-run push use the same credential environment. The
configured API account needs read access to the active workflow, its run list,
and the repository rulesets. It does not need a push grant. The probe reads
all ruleset pages and checks relevant details against the entire `e2e/`
namespace. It never assumes a bypass.

The probe, dispatch and settlement use the public GitHub mirror even if the
workspace sets `GH_HOST` for another repository.

A read-only account cannot see classic branch protection. If classic
protection blocks dispatch, the Factory alert reports the failure and the
unchecked range returns to the queue.

Run `python3 scripts/main-check-factory/coverage.py --json` to see the mode
and reason, including the first unmet prerequisite. Without `--json`, it
prints only the mode. Hardening prints the decision when each round starts.

| Reason | Mode | Meaning or action |
|---|---|---|
| `verified` | `here` | All local prerequisites passed. |
| `landing-another-host` | `another-host` | The landing setting delegates coverage. |
| `landing-setting-unreadable` | `off` | Check that the engine can report its landing setting. |
| `trigger-missing` | `off` | Install exactly one `factory-main-check` trigger. |
| `trigger-not-authorized` | `off` | Authorize the trigger as the workspace owner. |
| `trigger-paused` | `off` | Unpause the trigger. |
| `trigger-unscheduled` | `off` | Configure a recurring schedule for the trigger. |
| `trigger-run-mismatch` | `off` | Point the trigger at its expected `scripts/run.sh`. |
| `config-missing` | `off` | Install the trigger config in the workspace. |
| `config-invalid` | `off` | Check the config's JSON and required fields. |
| `checkout-mismatch` | `off` | Check the registered source checkout and repository name. |
| `scripts-missing` | `off` | Restore the trigger script and Factory scripts. |
| `controller-check-failed` | `off` | Run the registered controller with `--check` to diagnose it. |
| `github-unavailable` | `off` | Check the local main ref, mirror remote, release script, and `gh` installation. |
| `mirror-destination-mismatch` | `off` | Check the mirror's resolved Git push URLs. |
| `github-token-unavailable` | `off` | Check the configured account and its token in `gh`. |
| `github-api-unavailable` | `off` | Check GitHub availability and the connection. |
| `github-rate-limited` | `off` | Wait for GitHub's rate limit to reset. |
| `workflow-access-denied` | `off` | Check access to the workflow repository for the configured account. |
| `workflow-inactive` | `off` | Verify that the workflow exists and is enabled. |
| `runs-unreadable` | `off` | Check that the workflow run list returns valid data. |
| `branch-rules-restrict` | `off` | Check whether the branch rulesets can restrict an `e2e/` push. |
| `git-push-refused` | `off` | Check Git transport credentials for the mirror. |
| `probe-timeout` | `off` | The controller or GitHub probe took too long. |
| `probe-error` | `off` | The probe could not finish or the preflight returned no known reason. |
| `probe-unreadable` | `off` | Hardening could not read a valid decision from the probe. |
