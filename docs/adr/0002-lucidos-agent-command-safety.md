# 0002 — Lucidos Agent command safety: gate the dangerous slice, not every command

- **Status:** Accepted; its off-by-default ("ships dark") is superseded by
  [ADR 0644](0644-command-guard-on-by-default.md): the guard defaults on.
  [ADR 0948](0948-safety-copy-replaces-command-undo.md) replaces the Undo card
  with a safety copy that the agent restores from
- **Date:** 2026-06-08

## Context

The **Lucidos Agent** (the chat/trigger agent) runs `run_bash` / `run_bash_background`
/ `run_python` / `run_python_background` with **no pre-execution check of any kind**.
A command string flows straight from the LLM tool call to `/bin/sh -c <cmd>` (cwd =
workspace) or to the workspace venv. The only existing guards are the **circuit
breaker** (blocks calling the *same* target 3+ times — useless against a single
`rm -rf`), a **timeout** (kills hangs), and the **Stop button** (kills mid-run).
None of these stop a *destructive* command; they stop a *stuck* one.

By contrast, the **coding agent** (Claude Code session) already has a real
permission model: `--permission-mode acceptEdits` + an MCP permission-prompt-tool
that blocks the subprocess and renders a `PermissionCard`, backed by
`CodingAgentPermissionRequest` / `CodingAgentPermissionResolved` events, an
in-memory `CcPermissionState` (dedup + per-thread `session_allows` + broadcast
fan-out), an `AllowScope` (Narrow / Broad / Session), `derive_allow_pattern`, and a
persisted `~/.lucidos/cc-allowed-tools` allowlist.

The ask: add a safety mechanism for bash/python "screwups" **without forcing the
user to approve every command**. The cost we're avoiding is not *approval* — it's
*approving the safe 95%* (reads, curls, data crunching, in-`data/` writes — all
recoverable or harmless). The damage comes from a thin slice: irreversible
real-world side-effects (mutating `curl`, `osascript`, `mail`, `requests.post`,
spending money), out-of-workspace destruction, and catastrophic local commands.

Confirmed scope from the design dialogue:

- **Threat model:** primarily real-world side-effects (irreversible by nature);
  secondarily out-of-workspace *destruction*. Out-of-workspace **reads/edits/fixes
  are a wanted feature** (Lucidos fixing things on the Mac) — explicitly *not* a
  threat.
- **Blast radius is a risk signal, not a wall.** "Outside the workspace" never
  refuses on its own; it only bumps a command into a higher-risk lane.
- **Triggers** fire unattended — there is nobody to approve — so they get
  pre-authorization at setup instead of a runtime prompt.
- **Classifier** is hybrid: deterministic static rules for the obvious cases, a
  cheap LLM-judge for the ambiguous middle.

## Decision

Add a **command guard**: a pre-dispatch gate in the agentic loop
(`agentic_loop/run.rs`, where the circuit-breaker check sits today) in front of the
four bash/python tools. Every command is sorted into one **risk lane** and handled
accordingly:

| Lane | Examples | Action |
|---|---|---|
| **Safe** | reads, `git status/log/diff`, GET curl, in-`data/` writes, data crunching | run immediately, no gate |
| **Catastrophic** | `rm -rf /`, fork bomb, `mkfs`, `dd of=/dev/*` | hard-block + feed the reason back to the LLM |
| **Reversible danger** | in-workspace destruction; out-of-workspace `rm`/overwrite of git-tracked content | checkpoint → run → one-click undo |
| **Irreversible danger** | real-world side-effects; out-of-workspace destruction with no snapshot | **interactive:** pause-and-ask · **trigger:** pre-auth grant check |

The **interactive approval lane mirrors the coding-agent permission model** (the
user's explicit call: "permissions should have same design as for Claude Code").
We reuse the *design* — a `*PermissionRequested` / `*PermissionResolved` event
pair, an in-memory permission state with dedup + per-thread `session_allows`,
the `AllowScope` enum (Narrow / Broad / Session) + `derive_allow_pattern`, a
persisted allowlist file, and the existing `PermissionCard` UI — but **not** the
MCP path: the Lucidos Agent is in-process, so the block happens in the agentic
loop on the `QuestionWaitRegistry` substrate (exactly how the chat
`ask_user_question` tool already blocks and resumes), not via
`--permission-prompt-tool`.

The classifier is **hybrid**: a static fast-path settles Safe and Catastrophic
deterministically (zero latency, zero token cost); only the ambiguous middle hits
a cheap LLM-judge (Haiku) that decides reversible vs. irreversible vs. safe and
produces the card's one-line summary, **erring toward ask**.

Detailed architecture: `docs/plans/2026-06-08-agent-command-safety-design.md`.
Phased build: `docs/plans/2026-06-08-agent-command-safety-implementation.md`.

## Rationale

- **The win is selectivity, not approval.** A blanket approve-everything gate is
  exactly what the user rejected; it trains users to click through and protects
  nothing (the same "cries wolf" failure ADR 0001 identifies). Gating only the
  thin dangerous slice keeps the safe majority frictionless, which is the whole
  point.
- **Mirror, don't reinvent.** The coding-agent permission model already solved the
  hard parts — dedup of identical concurrent prompts, per-thread session-allow,
  persisted allowlist, restart-safe resolution, an answered-card render on reload.
  Mirroring its *design* (and reusing `AllowScope` / `derive_allow_pattern` /
  `PermissionCard`) gives the friction-reducers ("Allow for this thread", "Always
  allow") for free and keeps one mental model across both agents.
- **In-process, not MCP, because the Lucidos Agent is in-process.** CC needs the
  MCP permission-prompt-tool because it's a subprocess the engine can't reach
  into. The Lucidos Agent's loop runs inside the engine and already has a
  pause-and-resume primitive (`QuestionWaitRegistry`, `EventChannel::Chat`,
  `WaitingForUserAnswer`). Routing the chat gate through MCP would be a pointless
  detour.
- **Reversibility beats prevention where it's available.** Lucidos is
  event-sourced and git-backed; in-workspace destruction is cheaply recoverable
  with a checkpoint, so it routes to *undo* rather than a prompt. We only spend a
  user interruption on damage that genuinely can't be undone.
- **Triggers can't be asked.** A scheduled trigger has no human at the keyboard, so
  a runtime prompt would just deadlock it. Pre-authorizing a side-effect grant at
  trigger-creation time is the only model that lets a legitimate "email me the
  digest" trigger run autonomously while still hard-blocking ungranted side-effects.
- **Hybrid classifier balances the two failure modes.** Pure static rules are
  brittle and the LLM can phrase around them; a pure LLM-judge adds latency/cost to
  *every* command and is itself fallible. Static-for-the-obvious + judge-for-the-
  middle keeps the catastrophic cases deterministic and the common cases free,
  while the judge only runs where its judgment is actually needed.

## Consequences

- **Kept:** out-of-workspace fixing capability (location is a signal, not a wall);
  the frictionless safe path for the bulk of commands; one permission mental model
  shared with CC; restart-safe approval via the existing question substrate.
- **Added surface:** a new event pair + projection, an in-memory permission state,
  a persisted allowlist file, a classifier module, a Haiku judge call on the
  ambiguous middle, a checkpoint/undo path, and a trigger side-effect grant field.
  Each lands in its own phase so value ships before the expensive parts.
- **Given up / accepted limits:**
  - **The LLM-judge is the weakest link and is fallible.** "Is this `curl -X POST`
    a real side-effect or a harmless internal call?" is genuinely ambiguous, so the
    judge will have false positives (gating a safe command → friction) and false
    negatives (missing a novel side-effect → the screwup slips through). Mitigated
    by layering — catastrophic is caught deterministically, in-workspace misses are
    recoverable via undo, the judge errs toward ask — but there is no 100% version.
  - **Undo only covers in-workspace git-tracked content.** Out-of-workspace
    destruction is therefore routed to *ask*, not *undo*; a side-effect on the real
    world (sent email, charged card) is never undoable and only the prompt/grant
    guards it.
  - **A small latency/token cost** on the ambiguous middle (the judge call), and a
    little extra friction the first time a user hits a new dangerous category
    before they "Allow for this thread" / "Always allow" it.
- **Reopen criteria:** if the judge's false-rate proves too high in practice, fall
  back to static-only for the irreversible lane (accepting more misses) or move the
  judge inline into the main model's reasoning; if side-effects prove to flow
  mostly through dedicated tools rather than bash/python, narrow the judge's bash
  surface accordingly.

## Alternatives considered

| Option | Why rejected |
|---|---|
| **Approve every command** | Exactly what the user rejected; trains click-through, protects nothing. |
| **Static deny-list only** | Brittle; the LLM phrases around it; can't summarize for the card or judge novel side-effects. Kept *as one layer* (catastrophic + safe fast-path), not the whole answer. |
| **LLM-judge on every command** | Latency + token cost on the safe 95%; makes the common path slow for no benefit. Judge is reserved for the ambiguous middle. |
| **Hard-confine cwd to the workspace** | Kills the wanted out-of-workspace Mac-fixing feature. Blast radius is a risk signal instead. |
| **Reuse `UserQuestionAsked` for the approval card** | Works, but loses the session-allow / persisted-allowlist / dedup machinery the CC model already has — i.e. loses the friction-reducers that make "don't approve everything" real. Mirror the CC permission model instead. |
| **Reuse the MCP `--permission-prompt-tool` path for chat** | Pointless for an in-process agent; the loop already has `QuestionWaitRegistry` pause/resume. |
| **Undo-only, no prompts** | Can't cover irreversible real-world side-effects (the #1 threat) — you can't git-revert a sent email. Undo is the *reversible* lane only. |
| **Runtime prompt for triggers too** | Deadlocks an unattended trigger; nobody to click. Pre-authorize at setup instead. |

## Addendum (2026-06-25): Phase 5 grant extended to unattended coding-agent sessions

**Context.** Phase 5 gave a *trigger* a *side-effect grant* so its *Lucidos Agent*
(chat) command-guard runs could perform pre-authorized irreversible side-effects
unattended. But a trigger can also spawn a *coding-agent thread* (Claude Code /
Codex) — directly, or as an agent-spawned sub-thread of an orchestrator. Those
threads have their own permission flow (`CodingAgentPermissionRequest`, ADR 0005
for Codex), which waited **indefinitely** for a human to click the card. With no
human present, a trigger-spawned coding-agent thread that hit a sandbox
escalation / out-of-cwd write **hung forever** (observed: a nightly Codex
security scan stuck on `lucidos data write` to the workspace `data/` dir, blocked
by Codex's `workspace-write` sandbox).

**Decision.** The grant now **also governs unattended coding-agent sessions**, at
the shared permission chokepoint `engine::cc_permission::prompt_coding_agent_permission`
(both the CC MCP HTTP path and the Codex app-server bridge funnel through it):

1. **Attend mode by spawn-tree root.** `resolve_attend_mode` walks the thread's
   persisted `MessageOrigin` chain to its root. Human device at the root ⇒
   *interactive* (unchanged: emit a card, wait). Trigger/scheduler at the root ⇒
   *unattended*, inheriting that trigger's `side_effect_grant` from the in-memory
   registry (rebuilt from events at boot ⇒ restart-safe). A user-rooted tree
   stays interactive even when an agent spawned the leaf thread. A top spawn,
   by the `spawn_thread` tool or by `lucidos spawn-thread`, is not in its
   caller's tree: the walk stops there and a human answers. The CLI route was
   once read as unattended, which auto-denied cards in user-rooted work; see
   `docs/plans/2026-09-23-top-spawn-permission-cards-ask-a-human.md`.
2. **Static classification, no judge.** `classify_coding_agent_request` reuses the
   command guard's `static_classify` / `fallback_classify` (commands) plus a
   workspace-containment check (file writes) — deterministic, so the permission
   path can't itself stall.
3. **Decision (`decide_unattended`).** Benign in-workspace work → allow; an
   irreversible `SideEffectCategory` in the grant → allow; an ungranted
   irreversible side-effect → deny; catastrophic → deny. The unattended path emits
   **no** card events (mirrors the session-allow fast path), so it never hangs.
4. **Deny ≠ fail-run (the difference from chat).** The chat command guard returns
   `FailTrigger` and fails the whole run on an ungranted side-effect. The
   coding-agent path denies just the **one** request — the agent receives the
   denial and routes around it or reports the step failed. Applies regardless of
   the `command_guard` toggle (the coding-agent permission flow is always on).

**Non-goals.** No change to Codex's `approvalPolicy` (kept `on-request` so an
auto-**allowed** escalation actually runs — the benign work-tracker write
succeeds). No sandbox `writable_roots` change, no new persisted events / migration,
no LLM judge in the permission path. Interactive sessions are unchanged.

Implementation: `engine/cc_permission.rs` (`AttendMode`, `resolve_attend_mode`,
`RequestVerdict`, `classify_coding_agent_request`, `decide_unattended`). Plan:
`docs/plans/2026-06-25-trigger-coding-agent-inherited-grant.md`. See also ADR 0005
(the Codex app-server approval bridge this rides on).

**Amended by ADR 0628.** "Never hangs" now reads "never hangs past its
*permission wait*". A refused shape parks a card when a device is reachable.

**Superseded for coding agents by ADR 0641.** The unattended lane is gone.
Every coding-agent session takes the workspace grants, and a trigger needs its
*coding-agent grant* to start one at all.

## Addendum (2026-07-30): in-worktree writes auto-allow; session allows are durable

**Context.** Two defects made the coding-agent permission card fire constantly on
a Lucidos-source thread, and the ADR's own thesis — *spend a user interruption
only on the dangerous slice* — is what they violated.

1. Claude Code auto-approves in-cwd writes under `acceptEdits` **except** under
   `.claude/` and `.git/`, which it routes through `--permission-prompt-tool` in
   every mode and regardless of `--allowedTools`. Lucidos keeps all of its own
   agent configuration in `.claude/`, so editing a rule or a skill cost a click
   every time — and `BROAD_ALLOW_INEFFECTIVE` already hides the persisted
   "Always allow" button for those tools precisely because CC ignores the
   pattern. In ten days of a dev workspace, **every** card raised was an
   `Edit`/`Write` under `.claude/`. That is the "cries wolf" failure ADR 0001
   names and this ADR's Rationale explicitly rejects.
2. `PermissionState::session_allows` lived only in memory, so every
   Apply-with-restart wiped it while the thread itself resumed. Observed: a
   grant at 06:16, a `ChangeApplied` at 06:18, the same file re-asking at 06:23.
   That also breaks the `CLAUDE.md` statelessness rule — a user-visible grant
   held only in a `Mutex`.

**Decision.**

1. **An in-worktree file write needs no card.** At the shared chokepoint
   `prompt_coding_agent_permission`, a request in the `coding_agent_file_target`
   vocabulary whose target resolves inside the session's *own* worktree resolves
   immediately, emitting no card events (the silent fast path session-allow and
   the unattended path already use). Justified by the worktree being disposable
   and every change in it being reviewed in the Diff before Apply. Stated as
   "in-worktree", not "`.claude/`", so Lucidos does not encode CC's undocumented
   heuristic; the only observable delta *is* CC's protected paths. Containment
   is **resolved**, not lexical — both the root and the longest existing prefix
   of the target are canonicalized, because a lexical prefix check is escapable
   through a symlink inside the worktree pointing at an external directory
   (caught in review of this very change). Four limits: a `..` component fails
   containment; a relative path fails closed (resolving one needs the agent's
   cwd, which differs between repo-rooted and app coding-agent threads; both
   backends send absolute paths); any `.git` component still asks, checked
   before *and* after resolution (git metadata is the one in-worktree location
   absent from the reviewed diff — a written hook runs on the next commit);
   commands are never covered, so a `Bash` touching `.claude/` still asks. An
   unknown or unresolvable worktree root ⇒ fail closed.
2. **`AllowScope::Session` is durable.** `hydrate_session_allows` refills a
   thread's set from the persisted `CodingAgentPermissionRequest`/`Resolved`
   pair on the first prompt after a restart, re-deriving each pattern through
   the same `derive_allow_pattern` the grant used so the two sites cannot drift.
   Lazy (one query per thread per engine lifetime, on a path that was about to
   block on a human anyway) rather than a boot sweep. Only `allowed: true` **and**
   `persist_scope: "session"` hydrate. A query error leaves the thread
   unhydrated and the card renders — it fails toward asking.

**Alternative rejected: `--permission-mode bypassPermissions`.** The user asked
about "auto mode"; `acceptEdits` already *is* CC's auto-accept-edits mode, and
the only mode that silences these cards is `bypassPermissions`. It was rejected
because CC then stops calling the permission tool at all: no card for Bash, for
out-of-workspace writes, or for external side-effects, and the Phase 5 unattended
trigger grant above goes dark with it. That trades this ADR's entire selectivity
argument for a click on rules files.

**Non-goals.** No `--permission-mode` change. No change to Bash gating, to
out-of-worktree writes, to `resolve_attend_mode` / `decide_unattended`, or to
Narrow/Broad persistence. The chat command lane
(`Engine::pending_command_permission`) shares `PermissionState` and has the same
in-memory weakness, but persists a `command` string rather than a tool `input`,
so it needs its own extractor before it can adopt hydration — deferred. No new
event type, no migration, no UI change.

Implementation: `engine/cc_permission.rs` (`worktree_write_auto_allowed`,
`path_inside_worktree`, `lookup_session_worktree`, `hydrate_session_allows`,
`WORKTREE_WRITE_ALLOW_REASON`, `PermissionState::hydrated_threads`). Plan:
`docs/plans/2026-07-30-cc-permission-worktree-writes-and-durable-session-allows.md`.

## Addendum (2026-08-06): Undo removes what the command created, and a command that captured nothing shows no card

**Context.** A user ran a `run_python` step the guard classified `ReversibleDanger`
(it contained `shutil.rmtree(...)`), clicked **Undo**, watched the card flip to
"Reverted", and nothing observable changed. Two separate holes, both hit at once:

1. The step's destruction target was `.lucidos/tmp/...`, and `.lucidos/` is
   gitignored. `create_command_checkpoint` snapshots with `git add -A`, which
   honours `.gitignore`, so the destroyed directory was **never in the snapshot**
   and Undo had nothing to restore. The card was still offered.
2. The step's output, a plugin archive under `data/artifacts/`, was created after
   the snapshot, and the Phase 4 limit above says undo never removes created
   files. So the one file the user wanted gone stayed.

Together the card offered an Undo that could neither restore what the command
destroyed nor remove what it made, and then reported success. The user's third
observation was the one that shaped the fix: **Undo was a blind button.** There
was no way to see what the step had done before clicking, or what the click did
after.

**Decision.**

1. **Bracket the command with two snapshots, not one.** The pre image is
   unchanged. After the command returns, a **post** image is written the same way
   onto `refs/lucidos/command-post-images/<id>` (a separate namespace: git cannot
   hold both `refs/x/<id>` and `refs/x/<id>/post`). One
   `git diff-tree -r -z --no-renames` over the pair names exactly what that
   command created (`A`), overwrote (`M`) and deleted (`D`).
2. **Undo removes the files the command created**, lifting the Phase 4 limit.
   This is safe where the blanket `git clean` rejected above was not, and the
   difference is the post image rather than a change of nerve: anything that
   happened *after* the command cannot be in the `A` set, so the deletion is
   scoped to that one command's own output instead of to everything untracked. A
   second guard narrows it further: a created file is removed only if git still
   calls it unchanged against the post image, so a file the user has edited
   since is kept. That comparison is git's own (`read-tree` the post tree into a
   throwaway index, an index-wide `update-index --refresh`, then `diff-files`)
   rather than a blob-sha compare, because a sha compare is wrong for a symlink:
   git stores the link target path as the blob, while hashing the path follows
   the link and reads the target file, and a dangling link does not open at all.
   The refresh deliberately takes no pathspec, since `update-index <path>`
   re-registers that path from the working tree and would make every file
   compare equal.
3. **No card when the pair shows nothing.** An empty diff means the command
   changed nothing git-visible, so Undo would be a no-op in both directions.
   Both refs are dropped and no `CommandCheckpointed` is emitted. This is the
   fix for hole 1, and it is deliberately expressed as "did the snapshot capture
   a change" rather than as a rule about which paths are ignored, so the guard
   needs no ignore-awareness of its own.
4. **The card carries a diff.** `GET /api/v1/command-checkpoint/diff` returns the
   pre-to-post diff in the same `RepoDiff` shape the repository and change diffs
   already return, so the frontend renders it with the same components. The card
   also states what Undo will do, from `restores` / `removes` counts on the
   event.
5. **`CommandCheckpointed` moves from before the command to after it.** The
   decision now depends on the outcome. The card was never actionable early in
   any case: undoing a command that is still running would fight the running
   process.
6. **The refs survive the undo** (they back the diff viewer) and are reclaimed by
   an opportunistic sweep at checkpoint-creation time, 30 days after the pre
   image's commit date. Idempotence was already guarded by the persisted
   `CommandCheckpointReverted` event rather than by the ref's absence, so keeping
   them changes nothing there.

**Accepted limits.**

- **Content the snapshot cannot capture is still unrecoverable.** Widening the
  snapshot to ignored paths is not affordable: `.lucidos/` holds coding-agent
  worktrees, which are full repo copies. What changed is that such a command now
  says nothing instead of claiming a recovery it cannot perform.
- **A concurrent writer during the command's own execution window** can land a
  file in the `A` set. The window is one command's runtime and the byte-identity
  check narrows it further; distinguishing writers would need process-level file
  tracking.
- **Undo remains working-tree-only.** Removing a file that has since been
  committed leaves an uncommitted deletion, the same shape restoring a committed
  deletion already had.

**Non-goals.** No change to the classifier, the risk lanes, the judge, the
trigger side-effect grant, or the coding-agent permission path. No per-file
selective undo: the diff is read-only and Undo stays all-or-nothing for one
command.

Implementation: `engine/git_ops/checkpoint.rs` (`create_command_post_image`,
`diff_checkpoint_effects`, `CheckpointEffects`, `remove_created_files`,
`prune_expired_checkpoints`), `engine/command_permission.rs`
(`finalize_command_checkpoint`), `api/command_checkpoint.rs`, `api/diff.rs`,
`components/chat/CheckpointDiffModal.tsx`. Plan:
`docs/plans/2026-08-06-command-checkpoint-undo-removes-created-files.md`.

## Addendum (2026-08-24): an unattended REFUSAL denies; an unattended omission runs

**Context.** The unattended lane mapped `fallback_classify`'s `Safe` straight to
`RequestVerdict::Benign`. So every shape the Safe fast path deliberately refuses
to settle was re-settled as an auto-allow with no card and no human: command
substitution, a code-injecting `VAR=value` preamble, a path-qualified command
head, an out-of-workspace write target, an executable git config. A `Bash` or
`command_execution` request whose `command` field could not be read fell to the
same default. "Not a command request" and "a command request I cannot read"
were one `None`.

**The distinction.** The fast path declines a command for two different reasons,
and only one of them is a security judgment.

- A **refusal** is a shape where the head is not what runs, or not all of it.
  The allowlist refuses it on purpose. `command_guard::FastPathDecline` carries
  the full set.
- An **omission** is a head that is simply not on the allowlist. Its own header
  says the cost: a judge call, never safety. `cargo`, `npm`, `make`, `python`
  and `lucidos` are all omissions.

**The refusal set is coarser than an attack shape.** Separating `sort -o
/etc/crontab data/f` from `sort /etc/passwd` needs per-head flag arity, which
`WRITE_CAPABLE_READ_ONLY_HEADS` exists to avoid, so both are refusals. So are a
`/tmp` log redirect and a `./scripts/x.sh` head. That cost is accepted rather
than overlooked. A deny is one request, not the run, and the reason string tells
the agent which shape to retry with.

**Decision.** An unattended session denies a refusal, whatever the trigger's
grant, and still runs an omission.

1. `segment_safety` reports WHICH of the two it hit, and `JudgeInput` carries the
   answer as `fast_path_refused`. The chat lane ignores it: both outcomes route
   to the judge there.
2. `RequestVerdict::Unclassified` is the refusal verdict, and it also covers an
   unreadable command payload. `decide_unattended` denies it with no grant
   check, outranking the category the fallback derived from text the guard had
   already refused to trust.
3. `grant_covers_command` reads the same flag, so no stored grant covers a
   refusal either. On the coding-agent lane that check runs BEFORE
   classification, so it is the only thing standing there.
4. An omission stays `Benign`. Denying it would stop an unattended coding-agent
   session from building or testing anything. The worked example in the
   2026-06-25 addendum above is itself an omission: a trigger-spawned Codex
   scan running `lucidos data write`.

**Every unattended DENY is recorded; an unattended ALLOW still is not.** The deny
emits the ordinary `CodingAgentPermissionRequest` +
`CodingAgentPermissionResolved` pair, back to back, with the command redacted the
same way the card path redacts it. No new event variant: the timeline already
renders that pair as an answered card, and emitting both leaves the thread's
attention counter at zero. Without it the agent reports a failed step and the
user has no way to see what the engine refused, or why.

**Non-goals.** No new `SideEffectCategory` and no trigger-config change, so a
refusal is not grantable at all. No LLM judge on the permission path (the
2026-06-25 addendum's rule stands: it must not be able to stall).

Implementation: `engine/command_guard.rs` (`FastPathDecline`, `segment_safety`,
`bash_fast_path`), `engine/cc_permission.rs` (`CommandPayload`,
`RequestVerdict::Unclassified`, `record_unattended_denial`). Plan:
`docs/plans/2026-08-24-command-guard-bypass-cluster.md`.

**Amended by ADR 0628.** A refusal now parks a card for its permission wait when
a push can reach a device, and is denied when nobody answers. With no reachable
device, or a wait of `deny`, it is still denied at once.

**Superseded for coding agents by ADR 0641**, which removes the unattended lane.

## Addendum (2026-09-21): the ATTENDED coding-agent lane may reach the judge

Two earlier non-goals here said "no LLM judge in the permission path". Both were
written about the **unattended** lane, where the rule was that a trigger session
must never stall on a model call. They read wider than they were meant to, and
ADR 0005's 2026-09-21 addendum now puts a judge on the **attended** Codex lane.
This records the narrowing.

**What changed.** An attended Codex `command_execution` escalation is classified
before it raises a card, and skips the card on a `Safe` verdict. The static pass
answers first. Only the ambiguous middle reaches
`LucidosEngine::judge_command`, the same judge the chat lane uses.

**The stall rule still holds, and the unattended lane is untouched.** It returns
above the new gate, so nothing a trigger session does can reach a model call
here. The attended lane can afford one: the alternative on that lane is a card,
which waits for a human indefinitely, so a bounded model call is strictly the
faster branch. `judge_command` runs under `UNCAPTURED_CALL_BUDGET`, and its
deadline, its `Err` and a disabled toggle all resolve to the card.

**A refusal is still not judgeable.** The rule three paragraphs up stands: a
`fast_path_refused` shape never reaches the judge on the attended lane either.
The judge is handed the command text alone, so it cannot see the refusal.
`attended_command_allowed` is now the third permissive path denying it, after
the unattended lane and `grant_covers_command`.

**Both command-guard toggles gate the LLM half.** The master `command_guard` and
the `command_guard_judge` sub-switch, in the order `agentic_loop::run` reads
them. The master shipped off, so the judge half of this gate shipped off with
it. Since ADR 0644 the master defaults on, and only coding-agent auto-answer,
which defaults off, lets the judge answer a coding agent
(`cc_permission::judge_escalation_lane`).
The static half does not ask, and needs no model.

Implementation: `engine/cc_permission.rs` (`attended_command_allowed`,
`judge_escalation_lane`, `lane_allows_escalation`). Full reconnaissance:
`docs/plans/2026-09-21-codex-sandbox-escapes-are-classified-before-carding.md`.

## Addendum (2026-09-28): a human act in the spawn tree makes the session interactive

**Context.** A trigger asked the user a question, the user answered, and the
trigger's agent spawned a coding-agent child to do what the user chose. The user
then wrote in the child and answered its questions. The child still auto-denied
two out-of-workspace deletes as "unattended under a trigger". The walk read only
each thread's originating origin, so it found the scheduler at the root and
never saw the human.

**Decision.** The walk checks every thread it visits before reading its origin.
`human_acted_in` looks for a `MessageReceived` with a human origin or a
`UserQuestionAnswered` with a human actor. Either gives `Interactive`. Both read
the mode through `MessageOrigin::mode`, so "human" has one definition.

Timing does not matter: the walk runs per request, so it answers for the thread
as it is now. An unreadable answer counts as a human, as
`was_moved_to_top_level` already does.

**What interactive means here.** The session is treated exactly like one a
human started. The trigger's grant no longer applies, and a request it would
have settled shows a card. The workspace's "Always allow" grants and the Codex
escalation classifier now apply, as in every human-rooted thread, whether or
not the human is still looking.

A trigger run nobody touched keeps its grant exactly as before. An engine-actor
answer (orphan recovery) and an agent-mode spawn message do not count.

**Accepted cost.** A human act anywhere in the tree, at any time, reads as
attended. A human-mode origin is self-reported, so a token-less HTTP caller can
claim one. That caller can already start an interactive top thread with the
same grants, so this opens nothing new.

**Non-goals.** No change to the Lucidos Agent command guard, which already asks
on a human turn: a reply typed into a trigger thread runs as a chat turn. No new
event or migration.

Implementation: `engine/cc_permission.rs` (`human_acted_in`,
`resolve_attend_mode`). Plan:
`docs/plans/2026-09-28-a-human-in-the-spawn-tree-attends-the-session.md`.

**Superseded by ADR 0641.** Presence no longer decides anything for a coding
agent. Trust follows provenance, and the decision sits at spawn.

## Addendum (2026-10-09): a judge that fails asks

**Context.** On the chat lane, a judge call that never answered fell to
`fallback_classify`. That classifier runs everything outside its static
shapes, including shapes the fast path refused on purpose. So a judge outage
showed the user *fewer* cards, and only the engine log said why. Haiku 4.5's
retirement on Vertex would have made that the steady state for a Vertex-only
workspace with the guard on.

**Decision.** A failed judge call resolves to `JudgeVerdict::judge_failed`:
`IrreversibleDanger`, category `Other`, and a card summary naming the
failure. An interactive turn asks. An unattended trigger fails the run unless
it granted `other`. The judge-off switch still means the static classifier.
The Codex escalation lane already rendered the card on a judge failure, so it
is unchanged.

**Cost accepted.** A judge outage now costs a card per ambiguous command, and
an unattended run stops on one. Retries on 429 and 5xx already absorb the
transient failures, and a retired default model moves on by itself (ADR 0403).
What is left is a failure the user should hear about.

Implementation: `engine/command_judge.rs` (`JudgeVerdict::judge_failed`),
`engine/command_permission.rs` (`judge_or_fallback`). Plan:
`docs/plans/2026-10-09-haiku-4-5-vertex-retirement.md`.

## Addendum (2026-10-19): Email needs a messaging signal

**Context.** A read-only price check that fetched three public pages with
`urllib.request.urlopen` was blocked as "May perform an email or messaging
side-effect". The category question was asked of every command and offered no
"none" option. `email` was listed first, and an even split reads as the first
option. The lane fell below the safe bar, so the speculative category was
used. Nothing checked it against the command text.

**Decision.** Email is impossible without a messaging signal in the command
text (`command_has_messaging_signal`). A judge answer of Email without one
reads as `Other`, and the static map applies the same rule to `osascript`. The
clamp renames the category only, so the lane and the card still ask. The
category question gains a `none` option, listed first, which also reads as
`Other` on the irreversible lane. The Python signal list gains `urlopen(`,
`.request(`, `http.client` and `urllib3`, so more HTTP code reaches the judge.

**Rejected.** A static Safe verdict for a read-only urllib GET. Proving that no
body is sent needs a Python argument parser, and the substring check should
not loosen on a heuristic.

Implementation: `engine/command_guard.rs`,
`engine/command_judge_questions.rs`. Plan:
`docs/plans/2026-10-19-command-guard-email-needs-a-signal.md`.

## Addendum (2026-10-21): the out-of-workspace marker is evidence, not doubt

**Context.** A trigger that refreshed a workspace config file was blocked as
destruction outside the workspace. It ran quoted Python in a heredoc, and
every path in it was relative to the workspace. The judge's
`target_outside_workspace` marker reused the fast path's test, which reads any
word it cannot parse as outside. Quoted code is full of such words, so the
marker was true. The judge saw a file write and a flag that said a path lands
outside, and it answered `out_of_workspace_destruction`.

**Decision.** The marker reports evidence. `command_names_path_outside` sets
it only for a path that lands outside: an absolute path not under the root, a
`~` path, a `..` climb, or a variable in a path. On disk it also counts a path
that resolves outside through a link. It reads each quoted run as a candidate
too, so a path literal in quoted code still counts.

A `$` in single quotes cannot expand, so it does not count. The marker does no
glob expansion, since a `{` or `[` in code is not a glob. The Safe fast path
and the static fallback keep their own "cannot prove inside" test.

The judge's instructions now say where the command runs: the workspace root,
with `data/`, `.lucidos/` and every relative path without `..` inside it, and
`lucidos data write` writing under it. They also say what a false marker does
not prove.

A blocked trigger's remedy now reads "Check what the command does first". A
command that does not do what the reason says was misjudged and needs no
grant, only a re-run. The grant is the answer only to a real need, since a
grant given for a misjudgement lets every later command of that kind run.

**Rejected.** A clamp that moves an unsupported `out_of_workspace_destruction`
answer to the checkpoint lane. A path built at run time names no literal, so
the clamp would run real home-directory destruction behind a checkpoint that
cannot cover it. Widening the Safe fast path to heredocs or `python3 -c` is
rejected as well: parsing an embedded program in a shell line is the bypass
surface the 2026-08-24 addendum tightened.

Implementation: `engine/command_guard.rs` (`command_names_path_outside`),
`engine/command_judge_questions.rs`, `engine/command_permission.rs`
(`grantable_remedy`), `eval/command-judge/commands.toml`. Plan:
`docs/plans/2026-10-21-command-judge-marker-is-evidence.md`.

## Addendum (2026-10-22): a cd into the workspace root is no move

**Context.** Approval cards on the Lucidos Agent came far more often after
0.50. The agent had started to prefix commands with `cd <workspace root> &&`.
The judge read that `cd` as a move. Flash-Lite asked on the prefixed form 3
of 3 runs, and passed the bare call every run.

A thread grant also missed it. "Allow for this thread" stored `Bash(cd:*)`, and every head must be
granted, so a `python3` grant never covered the prefixed form.

**Decision.** The guard drops a proven no-op root `cd` before it judges a
command or matches a grant (`without_root_cd`). Only `cd <root>` as the first
command, followed by `&&`, `;` or a newline, drops. The target is a literal
path, and on disk it must resolve to the root. Every other shape keeps its
`cd`, which is the safe direction.

What reads the dropped form, and what does not:

| Reads the command after the drop | Reads the command as written |
|---|---|
| static classification after the hard gates, and the judge | the catastrophic deny-list and the secret read |
| the head list a grant must cover | the fast-path refusal and the exec-wrapper check in the grant lane |
| the head a grant stores, sent to the card as `grant_head` | the card's command text |

Python tools never drop anything.

**Why it is sound wherever the command starts.** The judge assumes a command
starts in the root. `run_bash` starts there. `run_bash_background` may start
elsewhere, but after a `cd <root>` that succeeds the rest runs in the root,
which is exactly what the judge assumes. The `cd` only fails when the root is
gone, and on disk the drop requires the target to resolve to the root.

**Rejected.** Switching the judge model. The fix is deterministic and belongs
in the guard, so the judge default stays Gemini 3.1 Flash-Lite.

Implementation: `engine/command_guard.rs` (`without_root_cd`,
`grant_covers_command`, `grant_command`), `engine/command_permission.rs` (`grant_head`),
`ThreadEvent::CommandPermissionRequested`, `PermissionCard.tsx`
(`commandGrantHead`). Plan:
`docs/plans/2026-10-22-command-guard-drops-a-workspace-root-cd.md`.

## Addendum (2026-10-22): the attended gate can allow `ReversibleDanger` for coding agents

`command_guard_coding_agents` lets the attended coding-agent command gate allow
`ReversibleDanger` and take a Claude Code `Bash` card, with no command
checkpoint. The lanes above are unchanged for the Lucidos Agent. See
[ADR 0005](0005-codex-app-server-protocol.md), 2026-10-22 addendum.

## Addendum (2026-10-24): `gh` reads settle Safe, and a grant skips the reads around it

**Context.** A Codex card asked about `cat …; ps …; rg …; gh run view … --json
status`. Every part reads. `gh` mapped to `CloudCli` whatever its subcommand,
so the line settled irreversible. The card then offered "Always allow `cat`
commands". `cat` already settled Safe, so that grant added nothing, and no
single click could cover the line.

**Decision.**

- A `gh` read settles Safe and carries no side-effect category, like a curl
  GET (`GH_READ_ONLY_SUBCOMMANDS`, `gh_call_is_read_only`). Group and
  subcommand must lead. `--web` and `auth status --show-token` act, so they
  keep carding. A write, a local write such as `run download`, and `gh api`
  keep `CloudCli`. `GH_CONFIG_DIR=`, `GH_PAGER=` and `GH_BROWSER=` join the
  code-injecting preamble names.
- `grant_covers_command` counts a segment the Safe fast path settles on its own
  as covered. At least one segment must still be granted, so no grant set
  answers for every read. A line holding `cd`, `pushd` or `popd` gets no Safe
  credit: the fast path assumes the workspace, so `cd ~ && echo x >> .zshrc`
  would pass. Every refusal before it still runs first.
- A coding-agent card names the first head the fast path does not settle, else
  the first head (`command_guard::grant_head`). The engine stamps it on
  `CodingAgentPermissionRequest` as `grant_head`. The chat lane keeps its first
  head.

**Accepted widening.** On the Claude Code lane with
`command_guard_coding_agents` off, a `git` grant now also covers a Safe read
chained to it, such as `cat <outside path>; git status`. That read alone still
cards. The Safe set is the one the chat lane already runs unasked, and a
secret read is never covered.

Plan: `docs/plans/2026-10-24-codex-read-only-gh-and-grant-head.md`.

## Addendum (2026-10-24): a scratch write and a literal heredoc body are omissions

**Context.** An attended Codex session carded, unjudged, on a handoff note: a
quoted heredoc written to `/private/tmp`, then `lucidos successor start`. Two
refusals caused it. The 2026-08-24 addendum accepted the first, a `/tmp` log
redirect, reasoning about the unattended lane only. On the attended lane every
such write became a card, while our own prompt steers agents to
`${TMPDIR:-/tmp}` (ADR 0456). The second: a backtick in a heredoc body read as
a substitution, even behind a quoted delimiter, where the body is literal text.

**Decision.** Both move from refusal to omission. Neither settles `Safe`.

- A *scratch target* (`docs/glossary.md`) is an omission: a redirect target
  under `/tmp/`, `/private/tmp/` or macOS's `/var/folders/<a>/<b>/T/`. Each
  segment below the prefix is plain text and none is `..`, so no `$`, backtick,
  glob or brace (`is_scratch_target`). zsh writes a redirect to every word a
  brace expands to, so `/tmp/{..,..}/x` would leave the dir. Any other outside
  target, and any path that only starts like one, stays a refusal.
- `${TMPDIR:-/tmp}/` is the form our prompt steers to. It counts only when the
  engine's own `TMPDIR` is unset or a temp dir, and the line names `TMPDIR`
  nowhere else (`tmpdir_trusted_for`). A bare `$TMPDIR` does not count: unset,
  as on most Linux hosts, it names `/`.
- The fast path skips the body and terminator line of each heredoc with a quoted
  delimiter (`blank_literal_heredoc_bodies`). A skipped body forces at least an
  omission, because the head may run its stdin as code (`sh <<'E'`). An opener
  inside quotes or a comment is text, and a here-string opens no body.
- Any shape where the walk could place a body differently from the shell skips
  nothing. That covers a delimiter it cannot spell, a `<<` or newline inside
  `${…}`, `$[…]` or `((…))`, and a backslash ending an unquoted body line.
- The catastrophic scan, the secret-path scan, the destruction scope and the
  out-of-workspace marker still read the whole command.

**Accepted residual risk.** An unattended session runs an omission, so it can now
write a scratch target. In the shared `/tmp`, another local user could plant a
link there first. A personal machine has no such user, and macOS's per-user
temp dir is mode 0700. A stored grant on the head (`Bash(cat:*)`) now covers a
scratch write too, since `grant_covers_command` refuses only refusals.

Plan: `docs/plans/2026-10-24-scratch-writes-reach-the-judge.md`.

## Addendum (2026-10-29): an MCP server setup is gated as the command it spawns

`setup_mcp_server` (and the grouped `mcp` tool's `setup` action) registers a
server and starts it at once. It took the command, arguments and environment
from the model, and the guard never saw them: `command_text` knew only the four
bash and python tools. So `sh -c '…'` as a server command ran with no
classification, whatever the guard settings.

**Decision.** The guard reads the spawn as the shell command line it amounts to,
and handles that line exactly as a `run_bash` command:
`[cd <cwd> &&] NAME=value … command arg …`.

- `command_guard_decision` maps the call to `run_bash` with that line before
  anything else (`mcp_setup_command_line`). Classification, the judge, the card,
  stored `Bash(…)` grants, the trigger side-effect grant and the secret-read
  gate then apply unchanged. A grant that allows a command through bash allows
  it as a server too, since bash could run it anyway.
- The spawn uses no shell, so every argument is one word: each is quoted where
  it holds anything but inert characters.
- The environment becomes a `VAR=` preamble, so the code-injecting name list
  applies. A stored credential shows as `<credential name>`, never its value.
- A server runs in the engine's working directory, and a bash command in the
  workspace root. When they differ the line starts with a `cd` there, so a
  relative path is placed where it lands. An unknown working directory refuses.
- The tool and the guard parse the call through one `McpSetupRequest`, so the
  guard sees the process that spawns. It refuses a command holding `=` and an
  invalid variable name, which the shell reading could misplace.
- The card summary leads with `MCP_SETUP_SUMMARY`: an allowed server runs the
  command again each time it starts, with no further card.
- A setup never takes the checkpoint lane (`mcp_launch_lane`). A checkpoint
  covers one run, and every later start reruns the command with none. So
  reversible destruction asks, and fails a trigger, as irreversible does.

**Two related parses fixed.** Both apply to every bash command, not only to a
setup.

- The head walk skipped any word holding `=` as an assignment. `./a=b cat x`
  therefore settled Safe, though a shell runs the program `./a=b`, and so does
  `nice` or `env` in front of it. Only `NAME=value` with a valid variable name
  now counts (`is_assignment_word`).
- The head walk split on whitespace and ignored quotes, so `A='x y' rm -rf /`
  read `y'` as the command and missed the catastrophic deny-list. Every
  rendered credential holds a space. An assignment now spans to its closing
  quote or past an escaped space (`assignment_token_span`).

**Starting a registered server.** A start spawns the stored command with no
model call to gate. So the guard records which launch lines were approved and
gates only a line nobody approved.

- The *launch line* is the setup line above, rendered by one
  `core::mcp_servers::LaunchSpec`. It has two modes. **Real** keeps plain env
  values. **Masked** shows each as `<stored value>`, because plain values are
  sealed at rest and a card, event or tool result must never copy them.
- A *launch approval* is a row in `mcp_launch_approvals`, keyed by server id
  and an HMAC-SHA256 of the real line under the secret store key. Writing one
  emits `McpLaunchApproved`. A changed command, argument, env value or working
  directory changes the fingerprint, so a re-registration asks again. The key
  matters: the rest of the line is readable, so an unkeyed hash would let a
  database reader guess a short sealed value offline.
- With the guard on, `McpManager::start_server_internal` refuses an
  unapproved line before it spawns. Every start passes there: the agent's
  `enable` and `start`, turn setup, the lazy start in a tool call, and Settings.
- With the guard on, `command_guard_decision` maps an agent `enable` or `start`
  of an unapproved server to `run_bash` with its masked line. It takes the
  setup's lane rule (`mcp_launch_lane`) and leads with `MCP_START_SUMMARY`.
  When the guard lets a setup or start through, it records the approval.
- A user's Start click, or a thread enable click, approves the line whatever
  the guard setting. Both routes now identify the caller first. Only the
  owner's registered device approves (`require_owner_device`). An agent's
  `lucidos mcp start`, the local token and an app document approve nothing,
  so their starts still meet the start gate.
- When the guard lets a launch through but the approval cannot be saved, it
  refuses the call. Otherwise the start gate would refuse and send the model
  back to a card it already answered.
- No migration approves existing rows. Every row came from a model call, which
  is exactly what the gate distrusts. Each asks once, then never again until
  its line changes.

| Guard | Setup | Approved start | Unapproved start |
|---|---|---|---|
| off | runs, records nothing | runs | runs |
| on (default, ADR 0644) | classified; Proceed approves | runs, no card | agent: classified, may card. Turn setup, lazy start, trigger: refused with a reason. User click: approves and runs. |

With the guard off the gate reaches nobody. The workspace audit's
`mcp-servers` section then lists each unapproved line and its static verdict.

**Known limits.** A masked line hides a value-driven danger, for example an
`LD_PRELOAD` value, from the classifier. The settings page does not show the
command, so a Start click approves a command the user cannot see there. A
trigger cannot ask, so a trigger thread with an unapproved server enabled
reports a failed start at turn setup.

## Addendum (2026-10-30): a write into git metadata is a refusal, and so is `git -C`

**Context.** The Safe fast path settles a `git` read on the premise that it
runs no program. Git reads programs from the repository config, so the premise
holds only while no Safe write can reach that config. One could:
`printf … >> .git/config` settled Safe as an in-workspace write, and the
following `git status` ran the `core.fsmonitor` it planted.

`git -C <dir>` was the second route. Git discovers a repository from `<dir>`,
and plain in-workspace writes can plant a bare one there (`HEAD`, `config`,
`objects/`, `refs/`). That is the same shape as `--git-dir`, which was already
refused. `git --bare` is the third: it reads the cwd as that repository.

**Decision.**

- Every write shape the fast path settles refuses a *git metadata* target
  (`docs/glossary.md`), inside the workspace or not. That covers a redirect, a
  create head, a write-capable read-only head and a curl or wget download. The
  shared predicate is `safe_write_target`: in the workspace and not git metadata.
- The match covers every spelling a supported platform resolves. It folds case
  (case-insensitive volumes, the macOS default) and drops HFS+-ignorable code
  points (git's own list). It also reads a glob or a zsh `(…)` group that could
  expand to the name, `dotglob` included. zsh's `>!` and `>>!` read as plain
  redirects, as `>|` already did.
- A brace word is spelled out, up to 64 words, and each word is checked. So
  `mkdir -p src/{a,b}` stays Safe. A sequence `{1..3}` reads as `*`, and a
  word past the bound is a refusal.
- On a `CommandSite::Workspace` the resolved path decides too, so a link into
  `.git` is caught. A glob in the last name counts when any entry it may
  match resolves into git metadata.
- `git -C` and `git --bare` are refusals whatever the value. The earlier test
  that settled `git -C some/repo log` Safe is reversed. An unattended coding
  agent now gets a deny for it and retries without `-C`.
- A write-capable read-only head refuses a git metadata name anywhere in its
  arguments, as it does an out-of-workspace path. So `tree -I .git` is a
  refusal although it only reads. Telling its output path from a pattern
  needs per-head flag arity, the same trade the out-of-workspace check made.
- Python code with a literal git metadata path is a refusal, as in bash.

**Accepted residual risk.**

- Python can build the path at run time (`'.g' + 'it'`). A static scan cannot
  bound that, the same residual as any other Python write.
- A `CommandSite::TextOnly` caller, the coding-agent lanes, sees no disk. There
  a link into `.git` laid down earlier is invisible, as for an out-of-workspace
  link.
- NTFS spellings (`git~1`, a trailing dot) are not matched. Lucidos ships no
  Windows build.
- A `cd` into a planted bare repository, then a `git` read, is not refused. On
  one line the `cd` takes the line to the judge, which reads only the text.
  Some coding-agent shells keep their cwd between calls. There the `cd` alone
  goes to the judge, and the next call's bare `git log` settles Safe.

## Addendum (2026-11-01): with the judge off, a refusal asks

**Context.** With the judge off, the chat lane classified the ambiguous middle
with `fallback_classify` alone. That classifier ignored `fast_path_refused`. A
shape the fast path refused, with no side-effect or destruction shape the scan
could name, settled `Safe` and ran with no card. Two examples:
`printf x >> .git/config && git status` and `PAGER=data/p.sh git log`. The
2026-10-09 addendum kept the judge-off switch as "the static classifier", and
that documented degrade covered this hole.

**Decision.** The owner chose to ask on a refusal rather than keep the degrade.

- A refusal with no other fallback verdict is `IrreversibleDanger`, category
  `Other`. Its card says the guard cannot see what the command runs while
  the judge is off. A trigger fails unless it granted `other`.
- A refused shape with an in-workspace destruction asks too, since a
  checkpoint covers only what the scan saw. The exception is Python
  destruction alone. A Python decline counts the destruction call itself as a
  refusal, so `shutil.rmtree('data/x')` still checkpoints. Add a shell-out, a
  network signal or a package install and it asks.
- An omission is unchanged: `cargo build` still runs with the judge off.
- The coding-agent lanes are unchanged. They already read the flag ahead of
  the fallback's lane.

**Cost accepted.** While the judge is off, every refusal costs a card. That
includes harmless ones such as `echo $(date)`, a path-qualified script head
and a Python `urlopen` GET.

Implementation: `engine/command_guard.rs` (`fallback_classify`,
`refusal_is_the_destruction`, `python_signal_beyond_destruction`).

## Addendum (2026-11-01): a proven workspace-local `lucidos` call settles Safe

**Context.** The built-in "Keep prices current" trigger failed. Its save step
was `run_python` code that called `subprocess.run` on `lucidos data write`, the
path `system-knowhow/model-price-check.md` prescribed. Any Python naming
`subprocess` was a fast-path refusal, so the LLM judge decided. It answered
irreversible with no category, and the trigger held no grant.

The 2026-10-21
addendum had made the marker evidence-based, but the verdict stayed with the
judge. A bare `run_bash` of `lucidos data write` was an omission, so it also
depended on the judge.

**Decision.** The static pass proves a few shapes and settles them `Safe`. This
narrows two 2026-10-21 rejections, `lucidos` and `python3 -c` / heredoc Safe
settlement, to these shapes only.

- **Workspace-local `lucidos` subcommands are Safe heads**:
  `data path`, `data write`, `model-prices`, `events query` / `count` and
  `knowhow list` / `read` (`LUCIDOS_WORKSPACE_LOCAL_SUBCOMMANDS`). Every other
  subcommand stays an omission, including `events emit`, `notify`,
  `spawn-thread` and `changes apply`.
- **The call must reach this workspace's engine.** It settles only with no
  `VAR=` preamble, on a line that names none of `LUCIDOS_API_BASE_URL`,
  `LUCIDOS_WORKSPACE` and `LUCIDOS_API_PORT` and uses no `printf -v`
  (`rebinds_lucidos_cli`). The three names also join the code-injecting
  variable names, so setting one is a refusal.
- **Python that shells out to a literal is judged as that literal**
  (`python_program_proof`). `subprocess.run`, `check_output`, `check_call` and
  `call` with a string and `shell=True` or a list of strings, and `getoutput` /
  `getstatusoutput` with a string, qualify. The rest of the code must carry no
  `python_side_effect_signal` and name no relocating call, `environ` or
  `putenv`. A non-literal argument, an unlisted keyword (`cwd`, `env`,
  `stdin`, ...) or any other use of `subprocess` keeps the refusal. A
  Catastrophic literal wins over the proof.
- **Inline Python in a bash line is judged as `run_python` of that code**:
  `python3 -c` with one quoted word, or `python3 <<'E'` with a quoted
  delimiter. Recursion between the two stops at depth 3.
- **Inline Python is held to a stricter bar than `run_python`**
  (`inline_python_is_proven`). It names no relocating call, since a link it
  makes can redirect a later Safe write on the same line. No string literal in
  it leads out of the workspace. A list element holding a control character
  fails, because the segment split ignores quotes.
- **A line that rebinds the CLI proves no inline Python.** The literal inside
  the Python cannot see an outer `printf -v`, so
  `printf -v X y; python3 -c '...subprocess.run("lucidos ...")'` would
  otherwise settle Safe.
- A proven construct reads as `true` for the fast path only. The catastrophic
  scan, the secret scan, the out-of-workspace marker and the static fallback
  still read the command as written.
- The price check's knowhow now saves with a separate `run_bash` call, which
  needs no subprocess.

**Accepted residual risk.** `python3 -c` puts the current directory first on
`sys.path`, and `run_python` does not. An agent that writes `json.py` into the
workspace root and then runs `python3 -c "import json"` runs its own file with
no judge. That is a deliberate construction, which the Python lane already
does not stop (`getattr(builtins, 'ex'+'ec')`). It aims at screwups.

A `data write` into `triggers/` or `apps/` now settles Safe. That equals a
`run_python` write there, which settles unasked already.

Implementation: `engine/command_guard.rs` (`lucidos_call_is_workspace_local`,
`rebinds_lucidos_cli`, `python_program_proof`, `inline_python_is_proven`,
`blank_proven_inline_python`). Plan:
`docs/plans/2026-11-01-command-guard-proves-workspace-local-lucidos-calls.md`.

## Addendum: workspace operation refusals distinguish execution from data

The workspace destruction floor inspects the operation and target within an
executable command. A mention of `pg_ctl`, `dropdb`, or a control URL in a
document does not establish such an operation.

The operation scan preserves shell quoting and places heredoc bodies with their
consumers. A shell or SQL interpreter can execute its input; a literal file
write cannot. Python literal subprocess calls reuse the existing lexer.
Known data calls may carry ordinary string contents without making them code.
Unknown execution, dynamic arguments and recursion limits retain conservative
refusals. Read-only database probes and control requests receive their own
classification rather than borrowing keywords from other commands.

This changes only the workspace operation floor. Filesystem destruction checks,
secret protection, normal classification and consent remain in force. Real
workspace destruction still precedes grants, for chat and both coding agents.
Regression pairs cover inert data and executed operations at the shared guard
and coding-agent gate.

## Addendum: one owner per harm

[ADR 0728](0728-command-guard-one-owner-per-harm.md) assigns each harm to one layer.
It defines the shared corpus, sandbox ownership, combined threshold, private paths, program grants
and native trigger write confinement. Static scope cards still precede execution. An observed
sandbox refusal may offer a folder grant and a new run.

## Addendum: proven in-workspace `cd` can share a program grant

A trigger can start a command with `cd data` and then run a program that needs
permission. A grant for `cd` does not cover that program. Chat, triggers and
coding agents now use `grant_head` to name the first segment that needs a grant.
The allow matcher still checks the whole command before a card offers a pattern.
A trigger that cannot offer a covering pattern explains why it opened no card.

Only the Bash tools pass launch evidence for a move below the workspace root.
The grant reader checks the original syntax, the effective launch environment
and each possible directory on disk. Unproven moves get no Safe credit.
Literal in-workspace moves and a plain stdin-only `tail` can count as covered;
writes and other programs still need a grant. This proof does not change
static classification, the existing root `cd` rule or the precedence of hard
refusals and standing denies.

## Addendum (2026-12-30): the MCP server list hides secret arguments

A key can sit in a server's arguments, as in `--api-key <value>`. The server
list printed it, and every thread can read that list.

**Decision.** The list masks each secret argument as `[REDACTED]`: the agent's
list, the API and `lucidos mcp list`. It uses the masker of the spawn log. The
guard, its card, the launch approval and the list's own static verdict still
read every argument.

The owner chose this over masking the card too. A card that hides an argument
asks for a yes to a command nobody can read in full.

`McpLaunchLine` holds both lines, and only the shown one can be serialized or
logged. The arguments stay unsealed in the database.

**Known limits.** No authority says which argument is a secret, so the masker
goes by name and shape. A bare key with no telling name or token shape is still
shown, and so is a value shorter than 8 characters.
