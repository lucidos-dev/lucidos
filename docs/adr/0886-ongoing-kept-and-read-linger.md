# 0886: Ongoing keeps pins and drafts in one tile and read rows until you leave Review

- **Status**: Accepted
- **Date**: 2026-12-11

## Context

Reading a reply could remove its thread from Review before the reader decided what to do with it. To keep working with it, the reader first had to find it again in Folders.

## Decision

Replace the Drafts tile with Kept, which lists pinned threads and unsent drafts. Keep a dimmed Read row with a visible pin in Review after the read request clears.

## Rationale

Pinning already answers how to keep a thread. Including pins and drafts in one tile preserves the four-tile grid from [ADR 0401](0401-drawer-ongoing-tile-selector.md). The lingering row makes pinning possible without leaving Review.

## Consequences

A pinned thread with a draft counts only as pinned. Held and archived threads stay out of Kept. A lingering row adds nothing to Review's count. It is local to the selected view and leaves when you switch tiles or groupings, archive the thread, or begin a new turn.

## Alternatives considered

A separate Pinned tile would make five tiles without making drafts easier to find. Keeping read rows until archive would turn Review into a history list. A pulsing pin would compete with other activity cues, so the pin uses a still accent.
