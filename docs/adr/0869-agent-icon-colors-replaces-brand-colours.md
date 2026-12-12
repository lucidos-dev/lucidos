# 0869: Device preference agent-icon-colors replaces agent-brand-colours with brand, theme, and muted looks across drawer, thread pane, and navigation history

- **Status**: Accepted
- **Date**: 2026-12-06

## Context

The Appearance toggle **Agent brand colours** used British spelling and only recolored thread drawer icons. It ignored thread pane actor chips and navigation history icons. A binary On/Off switch also left no way to tint icons with the active theme accent.

## Decision

Replace `agent-brand-colours` with the device preference `agent-icon-colors` (US spelling), offering three looks: `brand` (default), `theme`, and `muted`. Apply the preference across thread drawer rows, thread pane actor chips, and navigation history icons.

## Rationale

- One three-way preference covers every agent icon surface consistently instead of leaving the thread pane hardcoded to brand colors.
- Theme tokens (`--agent-icon-theme` defaulting to `var(--accent)`, `--agent-icon-muted` defaulting to `var(--text-muted)`) let every theme tune both non-brand looks.
- US spelling (`agent-icon-colors`) aligns the catalog key, Rust constants, TypeScript actions, `data-agent-icon-colors` attribute, search index, and knowhow.
- A database migration maps stored `true` values to `brand` and `false` values to `muted`, while `RETIRED_SETTINGS_ANCHORS` preserves old deep links.

## Consequences

- `agent-brand-colours` is retired in `docs/retired-terms.tsv` in favor of `agent-icon-colors`.
- Every theme automatically inherits working defaults for `--agent-icon-theme` and `--agent-icon-muted`, and can override either token.
- The legacy deep link anchor `appearance:agent-brand-colours` continues to reach the renamed Settings row.

## Alternatives considered

- **Keep a boolean toggle:** could not offer a theme-accent look alongside muted icons, and kept the narrow drawer-only name.
- **Per-surface icon color toggles:** split one visual choice into multiple settings for no clear user benefit.
