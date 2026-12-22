# 0915: Keep the full drawer startup population and batch chip layout

- **Status**: Accepted
- **Date**: 2026-12-21

## Context

The drawer took too long to show rows in large workspaces. A WebKit trace showed that fitting each context chip alternated layout writes with reads. That forced layout again for every mounted chip.

## Decision

Keep the startup membership in [ADR 0783](0783-thread-drawer-summaries.md) and the row window in [ADR 0431](0431-drawer-row-window.md). Batch chip fitting by read and write phase before paint.

## Rationale

The context chip's chosen width depends on the real font and line breaks. Use the existing calculation and reset the width if it adds a line. The batch gives the browser a fixed number of layout passes instead of one set per chip.

Refs register the work before layout effects run. The row window and the Ongoing transition flush queued fits before reading geometry. A microtask handles commits without those readers, so a change to a chip's text alone still fits before paint.

On a seeded workspace with 16,000 thread summaries, host WebKit at a phone width went from 279 ms to 181 ms. These medians measure list hydration to first drawer rows, with ten fresh contexts per version. Both versions mounted 43 chips, of which 22 wrapped.

## Consequences

The existing Current, Pinned and On hold rows remain reachable at startup. Archive still loads more rows automatically. Chip fitting changes neither the line count nor the row window's measured heights.

## Alternatives considered

- **Cap Current at startup.** That requires users to take another action to reach some rows and does not fix repeated layout. We did not ship the cap.
- **Fit after the first paint.** That lets a temporary width move rows and interferes with scroll restoration.
- **Replace the fit with CSS alone.** A fixed width keeps wrapping but does not shrink a wrapped chip to its longest line.
