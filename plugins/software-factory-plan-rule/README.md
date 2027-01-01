# Software Factory plan and hardening rules

The plugin keeps its existing ID and preserves the `software-factory-plan-proposal`
and `software-factory-plan-apply` hooks on `ChangeProposalChecked` and
`ChangeApplyChecked` through Stage 2. Those probes continue shadowing built-in
refusals that return before `ChangeProposed` hooks run.

Version 0.2.0 adds `software-factory-proposal` (`ChangeProposed`),
`software-factory-apply` (`ChangeApplyRequested`), and `software-factory-lane`
(`LaneLandingRequested`). Do not install or arm these three hooks until the
Stage 1 engine primitives (Phases 1 to 3) are merged and running. Those
primitives add option-bound `emits`, `WireAnswer::Refuse` action and re-entry
fields, exact-SHA Apply payloads, and `LaneLandingRequested`.

Once Stage 1 is running, bundle with `git archive` from
`HEAD:plugins/software-factory-plan-rule`, including only `manifest.toml`,
`hooks`, and `scripts`. Arm the new content hashes in **observing** mode while
keeping the engine's plan and hardening gates on. Observing decisions do not
block changes or write carry events. Do not use this version for cutover.

Version 0.3.0 adds a `trace` to every proposal, Apply and lane answer. It names
the proposal, approval and certificate events the verdict used. On a read
failure it names only the category: `database`, `git` or `evidence`. libpq and
Git details still never leave the script. Run an engine that parses `trace`
before you arm 0.3.0: an older engine reads the answer as invalid. Re-ask
refusals now name `factory_evidence.py plan-card`, which binds the new tap to
its own proposal.

## Evidence contract for repository writers

All four domain events use object payloads with a human-readable `summary`,
canonical absolute `repo_root` (the registered repository root, not the
worktree), and exact `branch_name`. Never include an `actor` in the evidence.
The event store uses that reserved slot for the engine's own actor stamp. The
hook reads the stamp separately from the evidence fields. Git object IDs are
full lowercase hex, not refs or abbreviated SHAs.

| Domain event | Additional fields | Emitter and validation |
| --- | --- | --- |
| `SoftwareFactoryPlanProposed` | `kind: "proposed"`, `plan_kind: "implementation"` or `"design"`, `plan_path`, `plan_version`, optional `variants: [{plan_path, plan_version, plan_kind?}]` | Emit from the target branch's coding agent. `plan_path` is a repository-relative regular file. `plan_version` is the lowercase SHA-256 of the committed UTF-8 plan with its first Proposed or Approved status line normalized to `- **Status**: Approved`. A `"design"` proposal rejects `"implementation"` variants and always resolves to `plan_only`, whatever scope an approval carries. Use the emitted row ID in the card's approval option. |
| `SoftwareFactoryPlanProposed` | `kind: "acknowledged_simple"` or `"bounded_security_fix"`, `commit_sha`, nonempty `reason`; `file_bound` for a security fix | Emit from the target branch's coding agent at the final snapshot. A bounded fix lists one to ten repository-relative paths; plan files may also be changed. A new snapshot needs a new acknowledgment. Neither variant is human approval. |
| `SoftwareFactoryPlanApproved` | `proposal_id` (the proposal row UUID), `plan_path`, `plan_version`, `scope: "implement"` or `"plan-only"` | Emit only via a `QuestionOption.emits` card answer for that proposal and version. The hook requires a stamped device actor plus a matching device-actor `UserQuestionAnswered` selecting a `UserQuestionAsked` option with matching `emits` fields. Direct `POST /events/emit` calls from apps or agent CLIs cannot provide approval. For a fork, list selectable bindings in the proposal and put the chosen fork on its option. |
| `HardeningPassed` | `commit_sha`, `tier: "fast"` or `"full"` | The target branch's coding agent emits this after the selected tier passes at that exact commit. Never emit at the start of a run or for a different HEAD. `fast` is for integrated children; it cannot cover proposal, Apply, a restored member, or a batch landing. |
| `HardeningCarried` | `commit_sha`, `tier: "full"`, `before_sha`, `base_sha`, `source_event_id` (nullable for a legacy certificate) | The landing hook alone returns this evidence. Do not emit it from `/harden` or an agent. The hook requires a full certificate for `before_sha` and trusted positive facts for both disjoint paths and main-check coverage. The runner stamps the `software-factory-lane` hook slug. |

Use the agent's normal origin-token path for `SoftwareFactoryPlanProposed` and
`HardeningPassed`, e.g. `lucidos events emit`. A source thread must have a
recorded Lucidos coding-agent `SessionStarted` for the same branch before the
evidence row. Do not write SQL events or use a device to stamp agent evidence.
The agent script is still trusted to report that review and tests actually
passed, just as it is for the legacy marker. No suite results are inferred from
a certificate's name alone.

## Hook inputs and compatibility

- Use the top-level `repo_root`, `branch_name`, and `files`. For proposal use
  `commit_sha`; for Apply use `snapshot_sha`, not `commit_sha` or the branch tip.
  `change_context.coding_agent_kind` is a Stage 2 classification fallback when
  no top-level kind is supplied. The hook does not use the context's marker or
  landing files on these sites.
- `LaneLandingRequested` supplies `commit_sha`, `is_lane_batch`, `remote`,
  `member_snapshots`, and optional `catch_up` with `before_sha`, `base_sha`,
  boolean `disjoint_paths`, and boolean `main_check_covered`. For a local restore
  include the exact original branch and snapshot files. Batches have no plan of
  their own: members were plan-gated at Apply, and the integration HEAD must have
  a full certificate even when a member is remote. For a remote single-member
  handoff, local plan and certificate evidence is unavailable; follow the
  source-workspace verdict and do not emit a carry. Member snapshots alone
  never certify the integration commit.
- A nonempty plan-only diff does not require hardening outside a lane batch.
  The plan still needs approval. An empty diff is not plan-only.
- Use legacy marker rows only when no trusted domain evidence exists for that
  gate on that repository and branch. Read plan text from the requested SHA;
  a legacy harden marker must match that SHA. A stale domain event, a superseded
  proposal, or a failed evidence lookup does not grant a fallback. A matching
  `ChangeApplied` consumes approved plans, acknowledgments, and certificates,
  while preserving an unapproved proposal recorded for the next round.
- `ChangeProposed` may return an action and re-entry prompt, Apply returns only
  a reason, and a batch hardening refusal may request a lane-thread re-entry.
- The script parses both TCP and Unix-socket `LUCIDOS_DATABASE_URL` forms and
  reads via `psql` in a read-only transaction. It makes no database writes and
  does not print credentials or connection errors. No workspace hook needs to be
  armed to run the Python unit tests.
