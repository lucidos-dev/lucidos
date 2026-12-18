# 0903: Promote Gemini 4 Hydrogen for short background calls and retire deprecated Gemini models

- **Status**: Accepted
- **Date**: 2026-12-17
- **Amends**: [0406](0406-command-judge-defaults-to-gemini-3-flash.md), [0426](0426-read-decision-leads-with-gemini-3-8-flash.md), [0448](0448-wake-decision-forced-with-a-measured-lead.md), [0477](0477-read-decision-predicates-and-steadiness-measured.md), [0515](0515-model-defaults-move-to-current-cheaper-models.md)

## Context

GitHub Copilot retired Gemini 3.8 Flash, Gemini 4 Argon and Grok 4.6 on
2026-12-14. Calls routed to those models returned HTTP 400 `model_deprecated`,
including the command judge. Google also deprecated Argon. Hydrogen is
served by Copilot, Vertex and OpenRouter; Carbon is the successor to Argon.

## Decision

Use Gemini 4 Hydrogen at `low` as the Gemini lead for the command judge,
wake decision and read decision. Give the shared short-call budget 30 seconds
per attempt and 45 seconds in total, up from 20 and 30. Leave the separate
prose-handoff, voice-answer-check, summary and compaction budgets alone.

Replace Flash with Hydrogen in grounding, the other auxiliary and compactor
fallbacks and automatic chat selection. Keep their order, and keep the
leading chat and coding-agent defaults. Retire the Flash family
pins directly to Hydrogen and Argon to Carbon on chat and trigger surfaces.
Remove the three withdrawn Copilot routes; Grok 4.6 remains available via xAI.

## Rationale

On Vertex, `lucidos-eval` compared the `low` tier of Hydrogen and Flash.
Both had full coverage, no call errors and no null wake probabilities.

| Task | Hydrogen (`low`) | Flash (`low`) | p50 / p95, Hydrogen vs Flash |
|---|---|---|---|
| Command judge (67 cases) | 64 agree; 0/29 false-safe; 1/28 over-cautious | 61 agree; 1/29 false-safe; 4/28 over-cautious | 8.2s / 21.1s vs 5.5s / 11.1s |
| Wake decision (51 cases × 3) | 0/27 missed and 0/24 noise in each run | 0/27 missed and 0/24 noise in each run | 5.3s / 19.3s vs 4.4s / 6.5s |
| Read decision, public corpus (87 cases × 3) | 0/35 missed each run; noise 0/52, 0/52, 1/52 | 0/35 missed each run; noise 1/52 each run | 5.4s / 20.4s vs 4.5s / 7.1s |

The command-judge harness reported 24.5s at p95, still within the new
attempt timeout. On read decision, 3 of 261 Hydrogen calls exceeded 30s;
the 45s total budget leaves room for a retry, not a guarantee of a verdict.
The slow Vertex requests sent `thinkingLevel: low`, used few output tokens
and did not retry; the delay was before the first token. A `medium` command
judge sample took 37.3s. The private 78-turn real-trigger read corpus was
unavailable, so the owner approved using the public read corpus for this move.

Hydrogen costs $1.50 input and $7.50 output per million tokens, matching
Flash's standard rates from 2027-01-01 rather than its cheaper introductory
rates. Cache reads cost $0.075 per million, half Flash's standard rate.
Copilot includes Hydrogen under the subscription. This is not a reason to
change the other providers' existing defaults.

## Consequences

- History keeps its labels, price cards, estimates and declared windows.
  Saved coding-agent selections are not rewritten; Copilot users with a
  withdrawn pin must choose a current model. Copilot errors still do not
  trigger silent metered fallbacks ([0836](0836-github-copilot-provider-and-universal-pi-model-route.md)).
- Ladder surfaces drop retired entries; Hydrogen is selectable but unbanded
  until a comparable Artificial Analysis cohort refresh. The older pair
  estimates stay associated with the models that were measured.
- Tree estimates use provisional Flash usage and timing seeds until enough
  Hydrogen compaction captures exist. The price applied is Hydrogen's.
- A builtin a workspace edited down to Copilot alone keeps that route. Its
  calls fail with Copilot's typed error; the migration never reopens a
  provider the user removed. Neither end of a retirement may be a user model.
- The Copilot wire contract is covered by a mock. Live Copilot forced-tool
  and deadline behavior still needs an authenticated smoke check.

## Alternatives considered

- Keep the old Gemini lead and route away from Copilot on refusal. That leaves
  the deprecated default in place and risks a silent switch to metered APIs.
- Use a higher Hydrogen effort. The `low` results met the accuracy criteria
  on the available sets. The slower `medium` sample gave no reason to pay for
  a larger reasoning budget on short decisions.
- Keep the 20s attempt cap. That discards part of the measured Vertex latency
  tail even when the provider returns a valid verdict.
