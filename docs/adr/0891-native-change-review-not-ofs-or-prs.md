# 0891: Factories stay workspace content, not an Open Factory Spec tree; a factory version is a point-in-time projection; changes get a native review, never a GitHub PR, which a multi-operator workspace can make required. Amends 0623

- **Status**: Accepted
- **Date**: 2026-12-12

Amends [ADR 0623](0623-team-workspace-factory.md) clauses 2 and 8. Builds on
[ADR 0014](0014-multi-workspace-redesign.md) (no auth in our code) and the
product philosophy (`docs/philosophy.md`, ramps in, never rooms).

## Context

Warp published the Open Factory Spec (OFS) v0.1 under the MIT License. It
declares a software factory as a repository tree:

- `factory.yaml` holds repositories, secrets, defaults and an optional
  *blueprint*, a stage graph with natural-language transitions and human gates.
- `workers/` holds agents, one of them the *foreman*, as Markdown prompts with
  YAML frontmatter.
- `automations/`, `runners/`, `webhooks/`, `scorers/` and `benchmarks/` hold
  triggers, cloud sandboxes, inbound sources, quality rubrics and pinned
  benchmark tasks.

Its pitch is "factories as code": version the factory, review changes through
pull requests, and measure each version. We asked whether Lucidos should adhere
to it, and whether team factory changes should go through pull requests.

Most OFS parts already exist in Lucidos under other names:

| OFS | Lucidos |
|---|---|
| automation | trigger |
| skill (`SKILL.md`) | the same convention |
| human gate | question card |
| governance | event hooks, permission grants |
| worker | coding-agent flows and knowhow |
| foreman and child runs | a root thread and its sub-threads |
| scorer, benchmark | closest to the improvement loop |

## Decision

1. **A Lucidos factory stays workspace content.** It is events, triggers,
   hooks, flows, knowhow and an app, built by prompting
   (`system-knowhow/building-a-software-factory.md`). Lucidos does not adopt
   OFS as its model and does not implement an OFS runtime.
2. **OFS is at most an input.** Importing a team's OFS tree as triggers, hooks,
   flows and knowhow is a ramp in, and stays open. Exporting a factory to run
   elsewhere is not pursued.
3. **A factory version is a point-in-time projection.** The factory at any
   moment follows from events plus the workspace and repository git history. No
   declarative tree is the authority. The common question is narrow: how one
   part, such as a trigger, a hook or a flow, looked before and after a change,
   to measure that change's impact. The whole factory at one moment is a rarer
   view of the same projection.
4. **Changes get a native change review, never a GitHub pull request.** Review
   happens on the change's thread, beside its Diff view and Apply. Lucidos does
   not hand review to a code forge.
5. **Native review is optional by default.** Any operator can ask for one, and
   any other operator can give one.
6. **A workspace with two or more operators can make review required.** It is a
   workspace setting, off by default, and it is unavailable with one operator.
   When on, every change needs approval from an operator who is not its author
   before it can land.
7. **Required review holds on every landing path.** Apply, Apply Now, Apply
   all, a standing apply and auto-apply still queue the change. It waits in
   the landing lane until a second operator approves it. Nothing bypasses it.

## Rationale

- **Events are the authority, and a YAML tree would compete with them.** OFS
  makes the file tree the truth. In Lucidos a factory changes through prompts
  and events, so a second declarative source would drift from them.
- **A version is a query, not a file.** Events already say what the setup was
  at any moment. Measuring a factory needs that projection, not a new format.
- **Impact is measured per part.** A team rarely asks what the whole factory
  was. It asks whether one change to one part helped. A per-part before and
  after answers that, and a whole-tree version answers it badly.
- **The blueprint adds little.** Its transitions are natural-language
  conditions, so a model still decides each step. The stage list it adds is
  what stage events already record.
- **Runners assume a cloud.** They need Docker images and instance shapes.
  Lucidos runs coding agents in local worktrees.
- **The spec is young and single-vendor.** Version 0.1 has one implementation,
  and Warp keeps control of it for now. Its strict schema will change.
- **A pull request flow is a room.** The discussion, approvals and history
  would live on the forge, and the change thread would shrink to a link.
  Native review keeps them in the workspace, where events attribute every act.
- **A pull request gives three things, and Lucidos lacks one.** Events record
  who changed what, and the thread holds the discussion. Only a required
  second approver is missing, so that is the one thing to build.
- **Required review is opt-in because a team chooses its process.** A solo
  workspace never sees it. A small team may prefer speed, and a larger one may
  want four eyes.

## Consequences

- ADR 0623 clause 2 changes: operator identity may now refuse one action,
  landing an unapproved change, in a workspace that turned required review on.
  Attribution, routing and read state work as before.
- ADR 0623 clause 8 changes: a config change that lands as a change falls
  under required review when the setting is on. A live config event with no
  change behind it stays live, attributed and undoable.
- Required review is a process gate, not a security boundary. ADR 0014 still
  holds: every paired device can reach a shell, so a determined operator can
  route around it. The setting stops mistakes and keeps a record. It does not
  stop an attacker.
- Native change review needs an implementation plan before any code. The plan
  settles three things: the approval event, who counts as a change's author,
  and how a queued change shows that it waits.
- The improvement loop may borrow two OFS ideas: scorers with labels, a
  passing score and a sampling rate, and benchmarks that pin tasks to commits
  to compare model setups.
- A team that wants its factory as an OFS tree can still ask Lucidos to import
  one. Nothing keeps the two in sync afterwards.

## Alternatives considered

- **Adopt OFS as the factory model.** Rejected: it moves the authority from
  events to a file tree, and it assumes a stage-graph runtime and cloud
  runners.
- **Implement OFS as a second, conformant runtime.** Rejected for now: the spec
  is at version 0.1 with one vendor. Revisit if a second independent
  implementation appears, or the spec moves to open governance.
- **Review factory changes through GitHub pull requests.** Rejected: it hands
  the review to another product's surface, and Lucidos is not PR-based on
  purpose. A trigger can still open a pull request on a target repository that
  uses them.
- **Require review only for factory files.** Rejected: it needs a path list
  of hooks, triggers, flows and knowhow, and that list drifts. One rule for
  every change is simpler.
- **Let an operator's own standing apply or Apply all skip review.** Rejected:
  it leaves a hole in a gate the team chose to turn on.
- **Always require review with two or more operators.** Rejected: a small team
  may not want the wait, so the team decides.
