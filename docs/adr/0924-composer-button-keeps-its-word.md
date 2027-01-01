# 0924: The composer's picker shrinks first, then the action button at its own cutoff, then icons fold: amends ADR 0576

- **Status**: Accepted
- **Date**: 2026-12-22
- **Amends**: ADR 0576 (compact faces by the row's width), ADR 0573 (the phone's round button)

## Context

ADR 0576 flipped the picker and the action button together below 36rem of row
width. The usual row still fits a labelled button at 21.5rem. So Apply became a
round icon with room to spare, in any split window at a larger UI scale. At
125 % that was every chat pane under about 800 px.

## Decision

**The row gives way in one order: picker, action button, icons.**

| Row content width | Picker | Action button |
|---|---|---|
| 36rem and up, desktop layout | full | word |
| 21.5rem to 36rem, or any wider phone layout | badge | word |
| under 21.5rem | badge | round |

`composerCompactFor` returns that state. The row publishes it as
`data-composer-compact`: absent, `picker` or `all`. The phone layout follows the
same button cutoff. Its picker is always the badge.

**The button's cutoff is fixed, never measured from the icons on show.** It
leaves room for four icons: side question, commands, attach image and Diff.

## Rationale

**The main action is the last thing to lose its word.** The picker's badge still
says which rung is on. A bare check mark says much less than "Apply".

**A face that follows the icons flips.** Diff, the to-do count and the waiting
indicator come and go within one thread. Reading them would swap the button
between word and icon at one width, which the user ruled out.

**One ordered state.** A round button beside a full picker cannot be written.

## Consequences

- A 390 px phone at 100 % keeps the round button. A phone of about 410 px and
  up, or a smaller UI scale, shows the word, its caret and a one-tap action.
- With a fifth or sixth icon in a tight row, an icon or two folds into the ⋯
  while the word stands.
- The caret opens its menu on the touch itself, as the round button does. WebKit
  can drop the click while the keyboard is up. The labelled face still acts on
  the click alone, since ADR 0225 prefers a repeated tap to an unasked action.
- `useComposerCompact.test.ts` sums the CSS widths. A wider button, badge or gap
  fails it until the cutoff moves too.

## Alternatives considered

- **Icons fold before the picker shrinks.** Lost: the icons lose their one tap
  sooner, and the user chose the picker first.
- **Room for all six possible icons.** Lost: the button goes round at 26.5rem
  with visible free space in the usual row.
- **Measure the real need on each render.** Lost: the button flips as icons come
  and go.
- **Keep the phone always round.** Lost: the user wants the word wherever there
  is room.
