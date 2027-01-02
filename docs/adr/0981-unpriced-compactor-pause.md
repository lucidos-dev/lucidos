# 0981: A capped Tree backfill pauses before a compactor model with no known price and asks the owner, rather than making the compactor model owner-only

- **Status**: Accepted
- **Date**: 2026-12-31
- **Amended by**: [0987: The Tree backfill cap reads only shipped prices](0987-tree-backfill-cap-reads-shipped-prices.md). A price in the workspace's file no longer resumes a run (decision 3), and the file is now covered.

## Context

A *Tree backfill* pauses at a spending cap that the owner confirmed in the Start dialog.
The spend counts only calls whose model has a price.
So a change to an unpriced model in mid-run let the backfill spend without limit.

An agent can cause that change. It can write `model_summary_compaction`.
It can also write `chat_model`, which the compactor falls back to ([ADR 0373](0373-tree-compactor-default-follows-the-configured-providers.md)).

## Decision

1. **The check sits at the call.** Before each call for a scope the backfill still owes, the compactor checks the exact model.
   A capped episode pauses when that model has no price and the owner has not allowed it.
2. **The owner answers, for one model and one episode.** The answer is an event, so a restart keeps it. An agent gets a 403.
3. **The pause follows the current model.** The run resumes by itself when the model gets a price or a priced model returns.
4. **Each compactor call is pinned to the model that was checked.** The router returns `GenerationStepRefused` where it would have moved to another version.

## Rationale

The cap is a promise about money, and only the call knows which model will be billed.
Every route to an unpriced model passes there: a preference, a fallback, a retired pick or a step between versions.

## Consequences

- An agent may still change the compactor's model. It can stop a capped backfill that way, but it cannot make it spend uncounted.
- An owner who picks an unpriced local model in mid-run answers once per run. A local address does not prove that a model is free.
- Calls on an allowed model stay outside the spend shown.
- A run that opened with no cap keeps going, because the Start dialog said so.
- Not covered: work after the backfill, and a price that an agent writes to `data/config/model-prices.json`.

## Alternatives considered

- **Make `model_summary_compaction` owner-only.** The chat model fallback would still reach the compactor. Agents would also lose a setting they may otherwise manage.
- **Refuse an unpriced model when the preference is written.** A later provider change or a step between versions gets past it. So does a switch made before the update.
- **Count an unpriced call at a guessed price.** Any guess is wrong for someone: free for a local model, or too low for a new flagship.
- **Hold the run as if the cap were reached.** Raising the cap would then resume uncounted spending, which is the bug.
