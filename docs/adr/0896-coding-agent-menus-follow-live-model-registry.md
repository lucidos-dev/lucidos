# 0896: Coding-agent menus derive curated rows from the live model registry, without discarding discovery or historical pins

- **Status**: Accepted
- **Date**: 2026-12-12

## Context

Chat retired models in Postgres while the four coding-agent pickers kept their
own catalogues. Opus 4.1 still appeared long after its release generation, and
adding an available route did not put the model in the corresponding picker.

## Decision

Derive the curated model menus from `ModelRegistry`. New coding-agent choices
use current builtins without a successor, subject to each driver's family or
route rules. Keep `default`, moving Claude Code aliases and Copilot Fusion as
backend controls, not model rows.

## Rationale

The model row owns its label, routes, order and retirement. A reload changes
the picker and validation together. Claude Code discovery and Copilot
entitlements describe the current account; they do not decide what Lucidos
considers current. Cache their reports, not the merged picker.

## Consequences

- Keep Claude Code's discovery order and fill gaps from the registry, as in
  [ADR 0488](0488-claude-code-offered-list-adds-curated-rows.md). Replace its
  curated file and `offered` override. Discovery cannot revive a withdrawn pin.
  An alias may still resolve to the user's configured target.
- Copilot only offers entitled rows after discovery. Match its reported wire
  ids to canonical registry ids without losing live effort or window metadata.
- Separate playback of a recorded pin from choosing a model. The registry
  retains historical route metadata. Pi also binds the pin to the session key.
  Historical Claude Code windows that differ from bare API windows stay in
  the driver, not on the API route.
- Rung estimate generation intersects evidence with the migrated catalogue.
  Retirement removes a surface entry, not the observations or price cards.

## Alternatives considered

- **Update the four lists in place.** The next retirement or route addition
  would leave them disagreeing again.
- **Use discovery alone.** Codex and Pi have no equivalent account menu here,
  and Claude Code can run pins that discovery does not report.
- **Drop historical models from the registry.** A picker decision must not
  shrink an existing session's window or prevent it from resuming.
