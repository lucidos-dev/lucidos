---
name: update-lucidos-models
description: Required for every Lucidos model addition across chat, Claude Code and Codex. Covers registration, routes, prices, reasoning, menus, comparable benchmark estimates, availability-aware ladders and cost-justified defaults. Also use for picker diagnosis or estimate refreshes.
---

# Update Lucidos models

Every model addition ships registration, estimates, ladder review and default review together (ADR 0732).
Use this ordered workflow across chat, Claude Code, Codex, Pi and Copilot.
A picker repair can use its conditional section; a model addition must complete every shared step.

## Required workflow

1. **Establish the contract.** Read the provider's model documentation and each affected CLI's discovery response.
   Record sources, supported ids, context windows, route-specific capabilities and documented effort defaults.
   Leave an undocumented API default effort absent; distinguish it from a CLI's model-only default.
2. **Register and route.** Call `reconcile_model_defaults` in a forward migration with a JSON array of complete definitions (ADR 0921).
   Include id, label, routes with wire IDs and windows, preferred_provider, vision, sort_order, default_effort and successor.
   Use explicit nulls where appropriate. Test clean and pre-existing manual IDs. Keep retirement and saved pin migration explicit.
   Preserve account-specific eligibility, explicit provider pins and older model selections.
3. **Price and reason.** Add dated cards in `llm/model_prices.json` from official prices, including cache and long-context tiers.
   Update route-specific reasoning support and request serialization, with protocol regressions.
4. **Verify menus.** Drivers derive curated options from the live registry. A builtin must have no successor and meet the driver's route or family rules.
   Do not maintain a second model list. Keep registry visibility separate from account discovery and provider availability.
5. **Refresh comparable evidence.** Follow **Refreshing the rung estimates** below for every affected ladder surface.
   Archive source records privately, validate the cohort and regenerate bands plus dominance metadata.
   Missing coding observations use the documented estimation path and remain explicitly estimated.
   Never invent measurements or copy scores between efforts.

   Missing cost or token evidence can leave pairs unbanded; report that coverage and review their ladder behavior explicitly.
   Missing observations never waive ladder or default review.
6. **Review available frontiers.** Check all-provider and single-provider setups, account exclusions and route-specific effort support.
   The Lucidos Agent default frontier uses available pairs and their generated dominators, retaining an available default rung.
   Resolve the route the router actually chooses before inspecting its availability; never substitute around a refusal or provider pin.
   Keep catalogue entries and stored overrides independent of automatic frontier filtering.
7. **Justify current defaults.** Compare capability evidence and input, output, cache and long-context prices against each existing default.
   Prefer the current supported generation when capability and cost justify it; release recency alone never authorizes an upgrade.
   Keep a substantially costlier successor as a premium option unless the owner chooses otherwise.
   Record the comparison and rationale whether the default changes or stays.

   Audit automatic chat selection, both default implementers and generic background fallbacks.
   Keep historical evaluation rosters and usage seeds attached to the models actually measured.
   Preserve stored model/effort preferences, explicit older-model pins and recorded thread selections; never migrate them to a new default.
8. **Verify and document.** Add protocol, provider-subset, frontier and default-preservation regressions for the affected surfaces.
   Update knowhow and glossaries, run the estimator tests, then complete `/harden` over the entire change.

### Completion checklist

- Registration, routes, prices, reasoning and affected menus agree on each supported model and effort.
- Active benchmark observations have comparable cohort evidence; missing measurements remain explicit estimates or documented unbanded coverage.
- Generated bands and all dominator identities pass subset parity and privacy checks; unrelated calibration changes are deliberate.
- Available frontiers, default retention, catalogue visibility and stored overrides pass their shared-reader tests.
- Every affected default has a capability and cost rationale, including any decision to retain its predecessor.
- Fresh-workspace choices and existing preference/thread pins pass regressions without preference rewrites.
- Knowhow matches the behavior, and the finished branch has a hardened marker.

## Claude Code discovery and picker

Read this section when Claude Code is affected.

Claude Code's `/model` picker uses its live discovery response (ADR 0325) and
fills gaps from the model registry (ADR 0488). The registry also supplies the
context window for historical pins.

## Where the list comes from

- **Discovery** (`crates/lucidos-agent-claude-code/src/model_discovery.rs`, probe in
  `crates/lucidos-agent-claude-code/src/claude_code.rs::probe_cc_models`). A cold Claude Code process, built
  like a session, gets one `initialize` control request and no prompt. Its
  reply's `models` array is the picker, in Claude Code's order, with its own
  labels and per-model effort tiers. The reply's account data is dropped.
- **Cache:** `<workspace>/.lucidos/cc-models.json`. Loaded at boot, refreshed
  in the background when missing, a day old, or when a session's handshake
  names a new Claude Code version.
- **Curated rows:** current Claude builtins in `models`, with `default`, moving
  aliases and 1M companions for eligible Opus and Sonnet models. These fill
  gaps in discovery and supply the whole picker before the first probe.

Discovery supplies labels, alias resolutions and model-specific effort tiers.
It cannot revive retired pins, or a versioned Claude model missing
from the registry. A moving alias can still run a user's configured model
without making that pin separately selectable. The picker, `chat_submit` and
`run_coding_agent` all use this list.

## When the picker looks wrong

1. Read `models_provenance` on `GET /api/v1/claude-code/commands`. `source`
   says `discovered` or `fallback`; `error` holds the last failed probe.
2. Read `.lucidos/cc-models.json` for what the last probe saw.
3. Check the engine log for `[CcModels]` lines.
4. A list that follows the user's pins is correct. `ANTHROPIC_DEFAULT_SONNET_MODEL`
   and friends change what `sonnet` resolves to, and the picker says so.
5. A *learned refusal* skips a model for automatic picks, not in the picker.
   `.lucidos/cc-refused-models.json` records each substitution with its version
   and account (ADR 0674). A model listing, version change or account change
   clears the corresponding refusal.
6. To force a re-probe, delete the cache file and restart the engine. Delete
   the refusals file too to drop the refusals.

## Retiring a pin and keeping its window

Retire the builtin to a current successor. Keep its registry row and price card
for historical sessions. The coding-agent window lookup reads the pin's route
metadata, not picker membership. An explicit `[1m]` suffix still gives Claude
Code its 1M window. Discovery, not the registry, resolves the moving aliases.

`STATIC_MODEL_LABELS` in `store/thread-events/exchange.ts` supplies labels for
older threads whose models no longer appear in a picker. Run the affected
`lucidos-agent-*` package tests after changes.

## Refreshing the rung estimates

`crates/lucidos-events/src/llm/rung_estimates.json` holds the *rung
estimates* (ADR 0525). It bands every estimated (model, effort) pair, and
lists each *ladder surface*'s shipped pairs (chat, Claude Code, Codex, Pi, Copilot) in
order, each with `on`. Each pair carries a `general_band` and a `coding_band`,
one per *intelligence profile*, plus token, cost and time bands. It also records every dominating pair identity for each surface pair.
Lucidos Agent runtime filters these identities by route availability. It holds no
raw figure: Artificial Analysis (AA) forbids republishing its content, and the
file ships to the public mirror. An intelligence band is a score in steps of
2 points, rounded half up (ADR 0527).

`estimate_rungs.py`, beside this file, writes it. Refresh it on every model
release, and when AA publishes a new index version.

Keep the inputs in `docs/plans/rung-estimate-inputs/`. The release drops
`docs/plans/**`, so they stay in the private repository and never ship. Its
README names each file's source.

1. **List the observations.** Add each measured model to `MODELS` in the
   script with the AA release name and observed tiers. Keep historical names
   and tiers for evidence import. The migrated registry and the driver rules,
   not this mapping or one account's discovery response, decide surface membership.
2. **Pull AA's Intelligence Index figures into `aa_rungs.csv`.** For v5.1,
   fetch each cohort model at `https://artificialanalysis.ai/models/<slug>`.
   The bare page embeds the effort records. Effort suffix links redirect to it.
   - **Re-pull every row from one snapshot, never only the new model.** AA
     re-versions its index, and a version change moves every score and cost.
     Rows from two versions make one model look far cheaper or costlier.
   - A model AA no longer scores has no row figures, and its pairs go
     unbanded. Keeping its old figures would mix versions again. Drop it from
     `FIT_MODELS` when it was there.
   Take the score as AA displays it, the cost per task, the time per task, the
   total output tokens and the output speed. The record names them
   `intelligenceIndex`, `intelligenceIndexCostPerTask.cost.total`,
   `intelligenceIndexTimePerTask`, `canonicalIntelligenceIndexTokenCount.output`
   and `timescaleData.medianOutputSpeed`.
   Newer pages expose first-party speed as `headline.outputSpeed` instead.
   - Leave a figure AA did not publish empty. A pair with no cost or no
     tokens is skipped, and stays unbanded.
   - A `(Non-reasoning)` variant is the `none` pair.
   - A variant named for no effort is the model's registry default effort.
     With no default effort, leave it out.
3. **Pull AA's Coding Agent Index into `aa_coding.csv`**, from
   `https://artificialanalysis.ai/agents/coding-agents`: each row's
   `indexScore` by its explicit model and effort. Retain complete source records
   in `coding-provenance.json`, using `coding_snapshot(records, source_url, extracted)`.
   It validates one evaluation cohort and preserves each harness version.
   Archive previous inputs before replacing the active snapshot.
   The generator checks CSV scores against this evidence before calibration.

   It does not cover every effort. A pair
   it lacks takes its general score plus its model's mean measured gap
   (coding minus general), flagged `coding_estimated`. A model with no
   measured pair has gap zero.
4. **Pull the other inputs.**
   - `openrouter_speed.csv`: each model's standard-tier throughput from
     OpenRouter's endpoints API. Take the endpoint whose tag is the vendor,
     and skip the pricier `fast` ones. Public endpoints can be read without a key.
     If authentication is required, read the workspace key into a shell variable
     with `psql`; never print it or put it in a command line.
     Missing or null throughput falls back to AA's speed.
5. **Check the prices.** The script reads each model's output price from
   the shipped *price table*, `llm/model_prices.json`, on the card in force
   today. A model with no card stops it. Add or update cards there first,
   following `system-knowhow/model-price-check.md`.
   - Preserve import evidence privately alongside the inputs: source URL,
     extraction date, exact variant/display label, model and explicit effort,
     harness and relevant settings. Do not infer an effort from a bare family
     name or copy one observation across efforts. A duplicate pair is an error.
     Historical rows without this evidence remain unverified; do not manufacture
     provenance retroactively.
6. **Export the migrated catalogue and run the script.** From the worktree root:

   ```bash
   LUCIDOS_RUNG_CATALOG="$PWD/.lucidos/rung-catalog.json" \
     ./scripts/test-engine.sh --package lucidos-engine-bin --package-targets -- \
       --test runtime_integration_tests export_rung_catalog -- --ignored
   PYTHONDONTWRITEBYTECODE=1 python3 .claude/skills/update-lucidos-models/estimate_rungs.py \
     docs/plans/rung-estimate-inputs --catalog .lucidos/rung-catalog.json
   ```

   Use `--print` instead of `--catalog` to inspect estimates without writing.
   When only membership changes, pass `--as-of` with the shipped `estimated`
   date to keep the original price cards and bands.
   The script's docstring states the blend and both profiles.
   Review every normalization diagnostic against the source variant and harness.
   The operational estimates use a cumulative maximum over effort within each
   model, on both profiles, before sorting and frontier selection. This permits
   ties and never claims evidence of strict improvement. Raw observations are
   preserved. `coding_estimated` means absent index coverage; even covered
   scores can be smoothed, as the generated source description states.
7. **Run the tests.** First run `PYTHONDONTWRITEBYTECODE=1 python3 -m unittest
   discover -s .claude/skills/update-lucidos-models -p test_estimate_rungs.py`.
   The hardening gate runs these import and normalization regressions too.
 `./scripts/test-engine.sh -- -- runtime::intelligence_ladder`
   checks every pair's fields and that each surface's on pairs form a
   frontier. The generated flags retain each shipped default.
   Lucidos Agent runtime flags use available dominators and retain its available current default.
   Test provider subsets, route refusals, default retention and stored overrides alongside the offline frontier. The tests
   also check that the file ships integer bands only. Its expected-ladder tests name
   the shipped rungs, so a refresh that moves them updates the tests in the
   same change.

### Coverage in Intelligence Index v5.1

- codex-cli 0.163.0 offers an `ultra` effort that no menu row offers, so it
  has no rung.
- The Coding Agent Index measures GPT-6.3 Astra at all five efforts.
  It measures Gemini 4 Hydrogen and Neon at High and Xhigh.
- GPT-6.2 Astra has coding measurements but lacks comparable general scores.
  Its pairs stay unbanded. GPT-6 Astra, GPT-6 Sol and the GPT-5.6 family
  also lack general scores. So do Gemini 3.1 Pro, Gemini 3.8 Flash,
  Gemini 3.1 Flash-Lite and Grok 4.6.
- AA publishes no cost for GLM 5.2 or Grok 4.20 at an effort chat offers,
  and does not list Laguna S 2.1 or Ox Alpha. It measures Muse Spark 1.2
  only at xhigh, which chat does not offer. The other free models have no
  default effort. Their chat pairs stay unbanded.
