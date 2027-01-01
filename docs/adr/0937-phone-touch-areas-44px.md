# 0937: Every phone button takes taps over 44 px: one token in the phone layout, reach through a host-only rule, and the composer's icons stretch to it but never claim it

- **Status**: Accepted
- **Date**: 2026-12-25

## Context

A user on an iPhone often missed Send. An audit of 50 phone screens found small
touch areas on all of them. The shared target was 36 px, one `mobile.css` rule
capped action buttons at about 34 px, and toggles had no extension at all.

## Decision

**On the phone layout `--icon-tap-target` is `max(2.25rem, 44px)`, and it sizes
every touch extension.** 44 px is Apple's published minimum. It is a px value
because a finger does not grow with the UI scale.

- One rule at the end of `host-components.css` extends the shared controls on
  both axes. It needs no pointer query, since a narrow window has the same layout.
- `shared-components.css` and the iframe sheets do not change. The engine serves
  them to app pages, whose authors own their spacing.
- Rows get room from `--compact-control-reach`, so two extensions meet between
  their controls instead of covering one.
- Beside another button, the reach stops at half the smallest gap the app uses. A
  group with a wider gap raises it. Groups that wrap or stack get a row gap of
  two reaches, and `e2e/touch-area-groups.ts` draws each of them wrapped.
- The composer's leading icons stretch to the token and shrink to 2.25rem before
  one folds. `usePromptActionCollapse` counts that floor, never the drawn width.
- `e2e/touch-area-probe.ts` measures every control by hit test. Its
  `SMALL_ON_PURPOSE` list names each exclusion and the reason.
- **Rows and text fields are `--touch-row-height`, 32 px, not 44.** They run
  across the menu or page, so a finger cannot miss them sideways. That covers
  dropdown choices, file rows, checkbox lines and text fields.
- The magnet and the scroll chevrons are drawn at 2.25rem, like Send.
- The probe also measures every element with a pointer cursor, so a tappable
  `div` cannot go unmeasured.

## Rationale

**Stretching icons may not move the fold.** Counting drawn widths would fold an
icon that still fits, only because its neighbours took the spare room.

**A constant first-icon margin, not a changed row padding.** `useComposerCompact`
measures the content width. Padding that follows its state would feed back into
it, and other padding would move the cutoff ADR 0924 set.

## Rejected

- **44 px in every layout.** Desktop rows are denser, and a mouse is precise.
- **44 px for text toggles in transcript lines.** The lines are about 17 px
  apart, so the conversation would spread out.
- **44 px for list rows and text fields.** The maintainer saw it rendered and
  found the padding excessive.
- **A coarse-pointer gate.** It misses a phone-wide window with a mouse.

## Consequences

- Short settings and list rows are a few pixels taller on a phone.
- A composer row with no spare room keeps icons 36 to 44 px wide.
- A new small phone control fails the spec until it reaches the target or gets an
  exclusion with a reason.
- iOS can still spend a tap on Send to accept an autocorrection (ADR 0262).
