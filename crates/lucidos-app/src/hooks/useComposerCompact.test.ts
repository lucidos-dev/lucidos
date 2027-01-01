import { describe, it, expect } from 'vitest';
// @ts-expect-error — Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error — same
import { dirname, resolve } from 'node:path';
// @ts-expect-error — same
import { fileURLToPath } from 'node:url';
import {
  ACTION_COMPACT_MAX_REM, PICKER_COMPACT_MAX_REM, composerCompactFor,
} from './useComposerCompact';
import { computePromptCollapse, type FoldGroup } from './usePromptActionCollapse';

const here: string = dirname(fileURLToPath(import.meta.url));
const css = (path: string): string => readFileSync(resolve(here, '../styles', path), 'utf-8');
const REM = 16;
const at = (rowRem: number, phone = false, remPx = REM) =>
  composerCompactFor({ phone, rowWidthPx: rowRem * remPx, remPx });

describe('the composer row picks its faces', () => {
  it('shrinks the picker first, then the action button', () => {
    expect(at(PICKER_COMPACT_MAX_REM)).toBeNull();
    expect(at(PICKER_COMPACT_MAX_REM - 0.1)).toBe('picker');
    expect(at(ACTION_COMPACT_MAX_REM)).toBe('picker');
    expect(at(ACTION_COMPACT_MAX_REM - 0.1)).toBe('all');
  });

  it('keeps the picker compact on the phone layout, and the action word where the row has room', () => {
    expect(at(PICKER_COMPACT_MAX_REM * 3, true)).toBe('picker');
    expect(at(ACTION_COMPACT_MAX_REM, true)).toBe('picker');
    expect(at(ACTION_COMPACT_MAX_REM - 0.1, true)).toBe('all');
  });

  it.each([12, 16, 20, 24])('keeps both cutoffs in step with the UI scale at a %ipx rem', (remPx) => {
    expect(at(PICKER_COMPACT_MAX_REM, false, remPx)).toBeNull();
    expect(at(ACTION_COMPACT_MAX_REM, false, remPx)).toBe('picker');
    expect(at(ACTION_COMPACT_MAX_REM - 0.1, false, remPx)).toBe('all');
  });
});

describe('the action cutoff is the room the row needs', () => {
  const rem = (source: string, pattern: RegExp) => Number(source.match(pattern)![1]);
  const rung = css('chat/rung-control.css');
  const row = css('chat/input-messages.css');
  const usualIcons = 4;
  const phoneRow = row.slice(row.indexOf('.prompt-actions-row > :not(.prompt-actions-right) {'));
  const iconRem = rem(phoneRow, /min-width: ([\d.]+)rem/);
  const phoneRoundRem = rem(phoneRow, /--send-round-size: ([\d.]+)rem/);
  const pickerRem = rem(rung, /\[data-composer-compact\] \.rung-control \{\s*--rung-label-width: ([\d.]+)rem/)
    + 2 * rem(rung, /\.rung-pill \.rung-trigger \{[^}]*padding: 0 ([\d.]+)rem/);
  const pickerBorderPx = 2;
  const wordRem = rem(row, /--action-slot-width: ([\d.]+)rem/);
  const roundRem = rem(row, /--send-round-size: ([\d.]+)rem/);
  const gapRem = rem(row, /\.prompt-actions-right \{[^}]*gap: ([\d.]+)rem/);

  const foldedAt = (rowRem: number, actionRem: number, remPx: number, icons = usualIcons) => computePromptCollapse({
    containerWidth: rowRem * remPx,
    pinnedWidth: actionRem * remPx,
    memberWidths: [...Array<number>(icons).fill(iconRem * remPx), pickerRem * remPx + pickerBorderPx],
    memberGroups: [...Array<FoldGroup>(icons - 1).fill('row'), 'cluster', 'cluster'],
    pinnedClusterCount: 1,
    gapPx: gapRem * remPx,
    moreWidth: iconRem * remPx,
  });

  it.each([12, 16, 20, 24])('folds none of the usual icons while the word stands, at a %ipx rem', (remPx) => {
    expect(foldedAt(ACTION_COMPACT_MAX_REM, wordRem, remPx)).toBe(0);
  });

  it('gives the word up only where it stops fitting, before any icon folds', () => {
    expect(foldedAt(ACTION_COMPACT_MAX_REM - 0.5, wordRem, REM)).toBeGreaterThan(0);
    expect(foldedAt(ACTION_COMPACT_MAX_REM - 0.5, roundRem, REM)).toBe(0);
    expect(foldedAt(ACTION_COMPACT_MAX_REM - 0.5, phoneRoundRem, REM)).toBe(0);
  });

  it('moves the phone fold only by the width Send grew', () => {
    const foldsBelow = (actionRem: number) => {
      let rowRem = ACTION_COMPACT_MAX_REM;
      while (foldedAt(rowRem, actionRem, REM) === 0) rowRem -= 0.0625;
      return rowRem;
    };
    expect(foldsBelow(phoneRoundRem) - foldsBelow(roundRem)).toBeCloseTo(phoneRoundRem - roundRem, 5);
  });

  it.each([[320, 4], [360, 5], [393, 6]])('at %ipx wide stands %i icons beside the round Send', (viewportPx, icons) => {
    const gutterAndPaddingRem = 3.75;
    const rowRem = viewportPx / REM - gutterAndPaddingRem;
    expect(foldedAt(rowRem, phoneRoundRem, REM, icons)).toBe(0);
    expect(foldedAt(rowRem, phoneRoundRem, REM, icons + 1)).toBeGreaterThan(0);
  });

  it('keeps the inline padding the same in every face set', () => {
    const padded = [...row.matchAll(/([^{}]*\.prompt-actions-row[^{}]*) \{([^}]*)\}/g)]
      .filter(([, selector, body]) => selector.trim().endsWith('.prompt-actions-row')
        && /padding(-inline|-left|-right)?:/.test(body));
    expect(padded).toHaveLength(1);
    expect(row).not.toMatch(/\[data-composer-compact[^{]*\{[^}]*padding/);
  });
});
