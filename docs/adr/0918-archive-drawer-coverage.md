# 0918: Page the drawer Archive by creation time with per-filter coverage

- **Status**: Accepted
- **Date**: 2026-12-21

## Context

[ADR 0783](0783-thread-drawer-summaries.md) made the Archive a global slice
ordered by creation time, the date the drawer shows. Its small first window
and pages meant frequent fetches in large Archives. A cursor inferred from
loaded rows could also jump past unseen threads after a filter change or an
out-of-window thread load.

## Decision

Load up to 500 eligible Archive summaries at startup and default to 200 per
continuation page (clamped to 1–500). Order both by `(created_at DESC,
thread_id DESC)`. The drawer sends `before` and `before_id` together; callers
that omit the latter keep the timestamp-only boundary. Saved and eligible
unarchived summaries stay unbounded.

Use the same response-or-actionable eligibility for the initial Archive and
ordinary continuation pages. A sub-selected trigger, repo or app facet keeps
its broader eligibility. It starts from now so newer threads omitted from
the initial window can still appear.

Track Archive coverage per applied filter. Seed the unfiltered boundary from
unsaved archived base rows. Advance it using the oldest base row on each
page, even if that row is unarchived. A resync resets network progress. Keep
older cached rows visible when the new window proves overlap. Keep the old
facet range visible until its first fresh page can confirm overlap.

Render the filtered Archive family if any member qualifies within the
covered range or is explicitly revealed. Sort families by their newest
qualifying member, including explicit reveals. A member outside the filter
can still nest with its family, but it cannot qualify the family on its own.
Restoring the focused thread does not reveal it on cold start. A reveal does
not change the page boundary.

## Rationale

The bounded first load reduces round trips without loading the entire
Archive. The thread ID breaks ties at the seam. Keeping coverage separate
from the cache means search, focus and family extensions cannot skip unseen
rows. A page with only unarchived rows still advances. The drawer yields a
frame before checking whether it needs another page.

Cold startup starts the summary request while the shell loads. The shell
owns Archive coverage and page-load state. When a refresh finds missing
unarchived rows, it loads reconciliation from the deferred thread-sync
chunk.

## Consequences

A resync may fetch cached rows again. The drawer merges those summaries by
version without hiding the covered range. Clearing a filter returns to its
own coverage rather than continuing from the last facet's oldest row.
Current, On hold and Saved keep their existing order. Use **unarchived** for
the wider state and **Current** for the section, as in
[ADR 0900](0900-canonical-ui-vocabulary-and-settings-paths.md). Persisted and
wire values stay unchanged.

## Alternatives considered

- Load the entire Archive at startup. The payload and drawer work would grow
  with the workspace's history.
- Sort by `last_activity`. A thread could move when activity changed, and the
  order would no longer match the date each row shows.
- Continue from the oldest cached row. A single old search hit or family
  extension could move that boundary past a gap.
