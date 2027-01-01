# 0881: Copilot is a fourth coding agent: a pinned, Lucidos-managed copilot binary driven over stdio JSON-RPC by copilot-sdk, amending ADR 0836 for stdio token delivery

- **Status**: Accepted
- **Date**: 2026-12-09
- **Builds on**: [0004](0004-codex-as-second-coding-agent.md),
  [0242](0242-every-model-call-records-cost.md),
  [0500](0500-coding-agents-pick-from-an-intelligence-ladder.md),
  [0509](0509-secret-column-isolation.md),
  [0525](0525-list-price-accounting.md),
  [0571](0571-one-coding-agent-permission-list.md),
  [0641](0641-coding-agents-trust-by-provenance.md),
  [0645](0645-agent-subprocesses-run-in-an-os-sandbox.md),
  [0795](0795-agent-runtime-trait.md),
  [0831](0831-pi-as-third-coding-agent.md),
  [0836](0836-github-copilot-provider-and-universal-pi-model-route.md)
- **Amends**: [0836](0836-github-copilot-provider-and-universal-pi-model-route.md)
- **Amended by**: [0885](0885-unified-managed-coding-agent-updates.md) unifies managed updates for all four coding agents.

## Context

Lucidos drives three coding agents behind `CodingAgentDriver` and `AgentRegistry`:
Claude Code, Codex, and Pi. It also supports GitHub Copilot as a model provider
for chat and Pi (ADR 0836).

GitHub Copilot Fusion orchestrates multi-step Cascade and Critique plans inside
the native Copilot CLI runtime. Copilot's inference API exposes no `fusion`
model ID, so Pi's model route cannot run Fusion High or Max. `copilot --acp`
ignores `fusionTier=high`, and `copilot -p` cannot steer mid-turn.

Microsoft publishes the official MIT Rust `copilot-sdk` crate (`2.0.x`), which
speaks protocol-4 JSON-RPC to the Copilot CLI runtime. Driving that runtime as
a fourth coding agent gives Lucidos sanctioned access to Fusion High, Fusion
Max, and single Copilot models.

Plans: `docs/plans/2026-12-09-copilot-as-fourth-coding-agent-design.md` and
`docs/plans/2026-12-09-copilot-as-fourth-coding-agent.md`.

## Decision

Add **Copilot** (`CodingAgent::Copilot`, wire value `copilot`) as a fourth
coding agent in a tier-7 leaf crate, `crates/lucidos-agent-copilot`.

1. **Managed binary and pin.** Lucidos downloads one pinned `github/copilot-cli`
   release archive (*managed copilot*) and verifies its compiled SHA-256 hash
   (*copilot pin*). A failed check leaves no binary on disk. `scripts/bump-copilot.sh`
   writes the pin. Settings also offers a folded `Use my own copilot binary`
   override (`coding_agent_copilot_path`).
2. **Spawned stdio only.** Lucidos depends on `copilot-sdk` (`2.0.x`) with
   `default-features = false`, disabling the default `in-process` C ABI and
   `bundled-cli` features. The driver spawns `copilot --server --stdio --no-auto-update --no-auto-login`
   inside Lucidos's OS sandbox and attaches via `Client::from_streams`. Every
   spawn sets `COPILOT_AUTO_UPDATE=false`, `COPILOT_DISABLE_KEYTAR=1`, and
   `COPILOT_TELEMETRY_DISABLED=true`.
3. **Credential boundary (amends ADR 0836).** ADR 0836 forbade passing any
   Copilot token into a coding-agent subprocess because Pi routed inference
   through the engine. For `CodingAgent::Copilot`, the runtime calls GitHub
   directly. Lucidos reuses the workspace's `github_copilot_accounts` `gho_`
   OAuth token and delivers it exclusively over JSON-RPC stdio via
   `GitHubTokenProvider` and `models.list_with_params`. The token never enters
   child env vars, argv, disk files, logs, or the Postgres agent role.
4. **Sandbox and profile isolation.** Copilot's own sandbox is disabled
   (`SandboxConfig::enabled = false`) because Seatbelt and bubblewrap cannot
   nest inside Lucidos's OS sandbox (ADR 0645). Each session uses an isolated
   Lucidos-managed `configDirectory` and `COPILOT_HOME` with
   `enableConfigDiscovery = false`, `enableRepositoryHooks = false`, and
   `enableHostHooks = false`. Nothing reads or mutates `~/.copilot`.
5. **Unified permission core and questions.** In-process SDK callbacks bridge
   `preToolUse` and `onPermissionRequest` into Lucidos's unified permission
   core (plan gate, open-question guard, Bash guards, `.copilot/` protection,
   and permission cards). `onUserInputRequest` bridges into Lucidos's in-band
   `RunningAgent::question_rx` and canonical `UserQuestionAsked` cards.
6. **Fusion menu and live entitlements.** The picker lists `Copilot Fusion` as
   one model alongside servable single Copilot models, mapping entitled tiers
   (`Standard`, `High`, `Max`) onto the effort selector. Entitlements come from
   `models.list_with_params` `auto.tiers`, filtering disabled tiers and refusing
   unentitled requests loudly without silent downgrade.
7. **Stream-side usage and fallback pricing.** Each `assistant.usage` event
   records a `ContextCaptured` event. The driver subtracts `cache_read_tokens`
   and `cache_write_tokens` from `input_tokens` so cached tokens are never
   double-counted. Registered models price at list (ADR 0525). Unregistered
   Fusion sub-models fall back to `copilot_usage.total_nano_aiu` converted to
   micro-USD (`total_nano_aiu / 100_000`, since `1 AIU = $0.01 = 10_000 micro_usd`),
   falling back to `cost * 10_000` only if `copilot_usage` is absent (ADR 0242).
8. **Session lifecycle.** Each thread derives a deterministic `sessionId` and
   calls `resumeSession` across restarts. Mid-turn follow-ups use `send` with
   `DeliveryMode::Immediate` or `Enqueue`. Interrupts call `session.abort()`.
   Side questions fork via `sessions.fork` and resume with no tools.

## What Phase 0 settled

Phase 0 ran `scripts/copilot-contract/run.sh` against pinned `copilot` 1.0.123
and `copilot-sdk` 2.0.10. All five gates passed.

| Gate | Empirical result |
|---|---|
| Auth (`gho_` via stdio) | `GitHubTokenProvider` delivered the `gho_` token over stdio with zero auth env vars. `create_session("fusion", High)` and `set_fusion_tier(High)` succeeded. No GitHub App `ghu_` fallback is required. |
| Entitlements (`models.list`) | Client-level `models.list` fails without a client token. `models.list_with_params` accepts `git_hub_token` over stdio and returns live models plus `auto.tiers` (`balance`, `hydrafusion`, `hydrafusion-max`) with `enabled`, `picker_visible`, `reason`, and `message`. |
| Fail-closed `preToolUse` | Explicit `deny` blocked execution. A panicked `preToolUse` hook failed closed (`tool_executed = false`). Calling `session.abort()` while a hook waited returned cleanly without executing the tool. |
| Permissions & `ask_user` | `onPermissionRequest` blocked tool execution until answered; reject prevented execution and approve ran it. `onUserInputRequest` enabled `ask_user`, received the prompt, and returned the answer. |
| OS sandbox & Linux libc | Copilot 1.0.123 booted and ran turns inside Lucidos's active macOS Seatbelt sandbox with Copilot's sandbox off, while writes to protected paths failed. Upstream ships dedicated `linux` (glibc) and `linuxmusl` (musl) tarballs for both `x64` and `arm64`, plus `SHA256SUMS.txt`. |
| Usage & token math | Live `assistant.usage` emitted per call with `model`, `response_model`, `input_tokens` inclusive of `cache_read_tokens + cache_write_tokens`, `output_tokens`, `cost` (premium multiplier), and `copilot_usage.total_nano_aiu` (`ai_credits_status = Complete`). Subtracting cache tokens yielded exact uncached input. |
| Lifecycle & isolation | Decoy `$HOME/.copilot` config and skills stayed untouched and unloaded. Deterministic `sessionId` preserved history across process restarts via `resumeSession`. `sessions.fork` plus empty `available_tools` ran with zero tools. `DeliveryMode::Immediate` steered an active turn. |

### Upstream release pin verified in Phase 0

Pinned `github/copilot-cli` release `v1.0.123` (`copilot-sdk` `2.0.10`, protocol
version 4):

- `copilot-darwin-arm64.tar.gz`: `0336aa28b5e8b7be070deeb7b6f56e483346aa8a0bca1a624386456669fc00ff`
- `copilot-darwin-x64.tar.gz`: `6f5c52598bdd91f38bf76dec53c1787ee1efefe84ee903f2725a2604c104eceb`
- `copilot-linux-arm64.tar.gz`: `cb0fd49a801a577c86ddc5bf860f428d128f18a1cb9e86c580f45751235d274c`
- `copilot-linux-x64.tar.gz`: `bf75bd960dc6e33b8293bc838bf70e0425d63e1f8ff8b8dae8cde00e24b3f103`
- `copilot-linuxmusl-arm64.tar.gz`: `33e0259245d36db7073420e7f02a956da306ce05e9f629e718b901426a4449f1`
- `copilot-linuxmusl-x64.tar.gz`: `53d352527d819db8a172c9ffb836ba15168de5792e6b4e51cfaa0d926e935a46`

## Rationale

- **Spawned stdio via `Client::from_streams`** avoids in-process C ABI crash
  risk and avoids bundling a proprietary runtime in Lucidos's tarball. It also
  lets Lucidos wrap the child in its own OS sandbox and process group.
- **Amending ADR 0836 narrowly** keeps Pi's engine-routed isolation intact while
  limiting Copilot's token exposure to stdio JSON-RPC in a sandboxed process.
- **Using `total_nano_aiu` over `cost`** prevents 10x pricing drift on
  unregistered Fusion sub-models because `cost` is a premium-request multiplier
  rather than dollar-denominated AI credits.
- **Querying `models.list_with_params`** gives authoritative seat and org-policy
  entitlements instead of hardcoding plan rules.

## Consequences

- Copilot runtime updates ship only after passing `scripts/copilot-contract/run.sh`
  and bumping the pin with `scripts/bump-copilot.sh`.
- Shell tools run as children of the Copilot process, which holds the `gho_`
  token in memory. The OS sandbox and unified permission core remain the active
  containment layers.
- Discarded Fusion draft edits are not rolled back by Copilot; Lucidos's
  per-thread git worktree isolates repository changes until Apply.
- Usage is stream-side (like Claude Code and Codex): a mid-call crash can lose
  the final sub-call's `assistant.usage` event.

## Alternatives considered

- **Add Fusion to Pi's loopback model route (ADR 0836).** Rejected: Fusion High
  and Max execute multi-step orchestration inside the Copilot runtime, not on a
  documented inference endpoint.
- **Drive `copilot --acp` or `copilot -p`.** Rejected: ACP ignores
  `fusionTier=high`, and `-p` cannot steer mid-turn.
- **Use `copilot-sdk` default `in-process` C ABI.** Rejected: it runs foreign
  native code inside the engine process with no crash or OS sandbox isolation.
- **Build a Lucidos GitHub App (`ghu_`) upfront.** Deferred: Phase 0 confirmed
  Settings `gho_` tokens work for Fusion High and entitlement discovery over
  stdio. A GitHub App remains an option if GitHub later restricts `gho_` tokens.
