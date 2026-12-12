# 0860: Desktop thread drawer header leads with Grouping and Filter and places the drawer toggle at the drawer's trailing edge while open. Partly supersedes 0276.

- **Status**: Accepted
- **Date**: 2026-12-04

## Context

ADR 0276 pinned the desktop thread-drawer toggle in the header's leading corner
for both drawer states. Under that layout, Filter sat after the toggle, while
Grouping and Search sat at the trailing end. Grouping and Filter are the two
controls that change what the thread list shows, yet they sat on opposite sides
of the title. On mobile, Grouping and Filter already sat together on the left.

## Decision

The desktop thread drawer header now leads with Grouping and Filter after
`--header-lead-inset`, followed by the pane-centred title and Search. The
thread-drawer toggle sits at the drawer's trailing edge while open and glides to
`--header-lead-inset` when the drawer closes, using
`left: max(var(--header-lead-inset), calc(var(--co) - 0.5rem - var(--header-icon-box)))`.
This supersedes ADR 0276's corner-pinned toggle position and desktop row order.
ADR 0276's sidebar glyph, Filter funnel, pressed highlight and fade rules still
hold.

## Rationale

Grouping and Filter both scope the thread list, so placing them side by side on
the left makes the desktop row match the mobile row. When the drawer switches
from Folders to Ongoing, Filter fades out in place while Grouping stays anchored
in the leading slot.

Moving the drawer toggle to the drawer's trailing edge keeps two icon slots at
each end of the row. The leading end holds `--header-lead-inset` plus Grouping
and Filter, and the trailing end holds Search plus the toggle. Both reserves
match ADR 0276's widths, so the centred title and drawer floor do not grow.

The toggle now uses the distinct sidebar glyph introduced by ADR 0276, which no
longer resembles Filter or the hamburger. One element transitions `left` across
`var(--duration-slow) ease` without fading, so the control never doubles or
ghosts.

## Consequences

- Desktop and mobile thread drawer headers share the same leading cluster:
  Grouping, then Filter.
- `.threads-header` replaces `--threads-row-lead` with `--threads-row-trail`
  (`calc(0.5rem + var(--header-icon-box) + var(--pane-header-gap))`). Both clip
  insets leave `--focus-ring-width` clearance so focus rings paint whole while
  shutting controls never slide under the toggle.
- The drawer's search field ends before the trailing toggle while open.
- DOM order in `AppHeader.tsx` matches visual order (Grouping, Filter, title,
  Search, toggle), and Tab order follows the focusable controls (Grouping,
  Filter, Search, toggle).
- Opening, closing, and collapsing the Conversation pane move the toggle along
  with `--co`, while pane resizing disables the transition.
- The drawer floor is unchanged at every UI scale.

## Alternatives considered

**Keep the toggle pinned in the leading corner (ADR 0276).** Keeps one resting
position across open and closed states. However, it either splits Grouping and
Filter across the title or widens the drawer floor by 80px for three leading
controls.

**Keep the toggle at the corner and move both Grouping and Filter to the
trailing end.** Leaves the leading end with only the toggle, breaks parity with
mobile, and crowds three controls (Grouping, Filter, Search) at the trailing
end.
