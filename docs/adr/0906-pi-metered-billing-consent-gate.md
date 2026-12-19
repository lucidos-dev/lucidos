# 0906: Gate Pi plan-to-metered transitions on owner tap; exclude native Claude Code and Codex

- **Status**: Accepted
- **Date**: 2026-12-17

## Context

Migrations or route edits can remove a plan-billed provider (such as GitHub Copilot) from a builtin model. Existing coding-agent thread pins stay untouched. A pinned Pi thread may then resume on a workspace with a token-metered provider: Vertex, xAI, OpenAI, an Anthropic API key or OpenRouter. Pi would then silently switch from `BillingMode::Plan` to `BillingMode::TokenMetered` without asking the user.

## Decision

The gate covers an unchanged pinned model that moves from a served `BillingMode::Plan` provider to a `BillingMode::TokenMetered` one. Auth-aware `billing::attribution` resolves both sides. The gate runs before admission writes settings, before Pi spawns and before a Pi side question runs.

It applies to every agent whose driver reports `uses_workspace_provider_routes`, which today is Pi alone. The engine never branches on the agent variant (ADR 0845).

The main turn parks on an engine-raised `Action::ContinueOnMeteredBilling` permission card. Only an owner device tap bound to `(model, target_provider)` approves it, never a batch pick or typed reply. The preflight-checked `(model, billing_provider)` pair is pinned onto `PiSessionKey`, and `pi_model_route` refuses any other call. Unapproved side questions fail closed. Native Claude Code and Codex drivers are deliberately excluded from this pre-spawn gate.

## Rationale

- **Pi routes through engine loopback endpoints.** Lucidos resolves Pi's upstream provider and auth-aware billing attribution before spawn and enforces every model call on the loopback route. That makes pre-spawn consent and dispatch-time enforcement exact and fail-closed.
- **Native Claude Code and Codex observe billing after spawn.** Both native drivers default to `BillingAttribution::Unknown` before their external CLI starts and only report billing evidence once the subprocess runs. Adding a pre-spawn gate for them would require a separate native auth-probing design and is out of scope here.
- **Served history prevents false clears.** `CodingAgentBillingObserved` now records the launched `model`, and consent history only trusts launches corroborated by a served main `Turn` `ContextCaptured` (never rejected dispatches or `SideQuestion` captures). A failed or rejected call therefore never tricks the next retry into skipping consent. A row that records `model` names the launched model, so its capture may carry a provider's versioned served id.
- **ADR 0836 Copilot fail-closed behavior stays intact.** Builtin model rows reduced to GitHub Copilot alone still resolve to `BillingMode::Plan`. They fail closed at Copilot, without raising the metered-billing card or falling back to a metered route.

## Consequences

- A pinned Pi thread whose plan route was removed parks on resume. It parks before settings are written or any metered call is sent. The card offers `"Continue on <Target Provider> (metered)"` or `"Cancel"`. The composer rung picker stays enabled, so the user can pick another model directly.
- A model with served plan history whose current billing cannot be verified is refused, not launched without a pin. The refusal names the plan provider to reconnect.
- Once the owner approves and a turn serves on the metered provider, subsequent turns on that model proceed without asking again. If the target provider drifts while the card is open or before dispatch, the engine raises a replacement card or refuses the call fail-closed.
- Only the owner's newest answer in an attempt chain counts. An older grant never outranks the provider the latest tap named, so a route that moves back raises a fresh card.
- A route change during a running turn does not refuse its remaining calls. The pinned session finishes the turn on the provider it was approved for, as a same-family fallback does on the OpenAI-compatible path. The next turn respawns on the new route and passes the gate again.
- Native Claude Code and Codex threads are unaffected by this gate; pre-spawn billing consent for native drivers remains separate future work.

## Alternatives considered

- **Rewriting saved coding-agent pins in SQL migrations.** Rejected: mutating user pins silently changes the model a thread uses without consent and does not protect against runtime route edits or provider toggles.
- **Allowing typed or batch answers to approve metered spend.** Rejected: metered spend requires an explicit owner device tap (`needs_own_tap`, `PickedBy::Tap`, `MessageOrigin::Device`), matching other high-impact engine permission cards.
- **Gating only at `run_session` spawn.** Rejected: `chat/process/run.rs` emits admission `CodingAgentSettingsChanged` before spawn, which would leak applied settings on Cancel. Gating at admission, spawn, side-question, and loopback dispatch closes every gap.
