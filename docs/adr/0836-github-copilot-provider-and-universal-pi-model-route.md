# 0836: GitHub Copilot is a Lucidos provider and Pi's model route serves all configured providers by wire family

- **Status**: Accepted
- **Date**: 2026-11-28

## Context

The Pi coding agent currently reaches models only through `crates/lucidos-agents-api/src/api/pi_vertex.rs`, which forwards Gemini 4 calls to the workspace's Vertex provider (ADR 0831).
A workspace without Vertex cannot use Pi, and users with a GitHub Copilot subscription cannot run Pi or the Lucidos Agent on Copilot.

Live inspection of GitHub's published terms (`docs.github.com`, 2026-11-28) and pinned pi 1.7.0 established three facts:

1. GitHub publishes no official self-serve third-party Copilot inference API.
   Individual seats follow GitHub Terms of Service Section J (*AI Features*) and Section H (*API Terms*), which lets GitHub suspend access at its discretion.
   Business and Enterprise seats follow the *GitHub Generative AI Services Terms* or Microsoft Product Terms, and GitHub's Acceptable Use Policies ban impersonation.
2. Third-party harnesses (including pinned pi 1.7.0) run GitHub's OAuth device flow with VS Code Copilot Chat's client ID (`Iv1.b507a08c87ecfe98`).
   This is standard practice across third-party coding harnesses, for example OpenCode and Neovim's `copilot.lua`, because GitHub offers no official third-party inference API (fact 1).
   They exchange the GitHub token at `https://api.<domain>/copilot_internal/v2/token` for a short-lived Copilot session token carrying a `proxy-ep` claim.
   Inference uses Copilot client headers and speaks three wire APIs: `anthropic-messages` (Claude), `openai-responses` (GPT, Grok), and `openai-completions` (Gemini).
3. Proxying those three wire APIs beside `google-vertex` covers every configured Lucidos provider: Vertex, GitHub Copilot, Anthropic, Claude Gateway, OpenAI, ChatGPT Plan, OpenRouter, xAI, Local, and OpenCode Free.

## Decision

Add `ProviderKind::GitHubCopilot` (`github-copilot`, label `GitHub Copilot`) as a Lucidos-owned provider for both Pi and the Lucidos Agent.
Generalize Pi's loopback model route into four native wire-family routes under `/api/v1/coding-agents/pi/` (`vertex`, `anthropic`, `openai-responses`, `openai-completions`), dispatching through `model_registry::resolve_route` to every configured Lucidos provider.

## Rationale

Owning the GitHub Copilot login, token exchange, and inference proxy inside the engine preserves every ADR 0831 invariant.
No Copilot token ever reaches the pi subprocess, its profile directory, the agent sandbox, or the Postgres agent role (ADR 0509).
Per-session loopback keys, Pi menu enforcement, and route-side usage accounting apply uniformly across all four wire families.

Workspace-scoped encrypted storage in `github_copilot_accounts` matches `claude_gateway_accounts` (ADR 0508) and `chatgpt_plan_accounts` (ADR 0636).
Supporting an optional GitHub Enterprise Cloud domain (`*.ghe.com`) alongside `github.com` covers individual, SAML SSO, EMU, Business, and Enterprise seats.
A per-workspace single-flight cache serializes `copilot_internal/v2/token` refreshes and routes each call to the tenant's `proxy-ep` host.

Routing `GitHubCopilot` after dedicated single-vendor plans (`ClaudeGateway`, `ChatGptPlan`) and ahead of pay-per-token APIs uses the subscription first without overriding a dedicated plan or `preferred_provider`.
Pricing at list (ADR 0525) and refusing silent fallback to pay-per-token APIs protect against surprise spend (ADR 0636).
Excluding Copilot from keep-alive beats and the workspace app proxy keeps background work off the user's subscription.

Generalizing Pi's model route by native wire family unlocks Pi for every workspace that has any configured provider, with no wire translation layer.

## Consequences

- Pi unlocks whenever any configured Lucidos provider serves a Pi model (`provider-missing` replaces `vertex-missing`).
- Users sign in to GitHub Copilot via device flow in Settings -> Providers, including from phone PWAs and remote gateways. ADR 0960 withdrew the CLI `sign-in`.
- Only models already registered in Lucidos's model registry get `GitHubCopilot` routes; new models wait for `update-lucidos-models`.
- Unconfigured-model errors still name the primary API route, not Copilot.
- We accept the shared ToS and breakage risk of calling `copilot_internal/v2/token` with Copilot headers: GitHub can change headers, rotate client IDs, or restrict access without notice.
  The shared industry precedent is part of why we accept it.
  Many third-party harnesses already use VS Code Copilot Chat's client ID because no official alternative exists, so Lucidos adds no new kind of exposure.
  The precedent lowers the risk of singling out Lucidos. It does not remove the risk: GitHub can still act against that client ID for every harness at once.

## Alternatives considered

- **Delegate Copilot auth and inference to pi's built-in `github-copilot` provider.**
  Rejected: this would put Copilot tokens inside pi's subprocess environment and profile, breaking ADR 0831 credential isolation, route-side usage recording, and Lucidos Agent reuse.
- **Keep Pi Vertex-only and add a Copilot-only sidecar route.**
  Rejected: the three Copilot wire APIs beside `vertex` already cover every Lucidos provider.
  Restricting them to Copilot would duplicate routing and still leave other non-Vertex workspaces locked out of Pi.
- **Silently fall back to pay-per-token APIs when Copilot returns 429 or quota errors.**
  Rejected: silent fallback spends a user's API key without consent (ADR 0636).
