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
An unlinked reservation expires after 15 minutes.
Settlement can retry for a day. No verdict holds up a landing.
For GitHub lookup and read errors, the first two consecutive failures finish
quietly. The third and later failures alert. The state directory stores the
count for the active check and operation. A successful request clears it.
A request error at the link or settlement deadline alerts on that fire.

`status.py --json` reads the check range, findings, and repair owner. From a
host shell, set `LUCIDOS_WORKSPACE` to the workspace running Software Factory.
Both status and the controller read only events after the last snapshot restore.
They stop if the engine cannot read the restore boundary.

`coverage.py` reports `here` only when an owner-authorized trigger is scheduled
and unpaused, the checkout and scripts match, and the engine and GitHub checks
pass. The release mirror's resolved push URLs must include the workflow
repository. Otherwise, the workspace's landing setting can designate coverage
on `another-host`. Without either, hardening runs the full suites.
