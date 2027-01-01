import { describe, it, expect } from 'vitest';
import postcss, { type AtRule, type Rule } from 'postcss';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const INPUT_CSS = resolve(here, '../chat/input-messages.css');
const REACTIONS_CSS = resolve(here, '../chat/reactions.css');

const ROW = '.compose-destination-row';
const PICKER = '.compose-destination-row .compose-destination-picker';
const TRIGGER = '.compose-destination-row .compose-destination-picker .dropdown-trigger';

type Layout = 'any' | 'phone' | 'touch';

function layoutOf(rule: Rule): Layout | 'other' {
  const parent = rule.parent;
  if (parent?.type === 'root') return 'any';
  if (parent?.type === 'atrule' && (parent as AtRule).params.trim() === '(--phone-layout)') return 'phone';
  if (parent?.type === 'atrule' && (parent as AtRule).params.trim() === '(pointer: coarse)') return 'touch';
  return 'other';
}

function declarationsOf(selector: string, layout: Layout, sheet = INPUT_CSS): Record<string, string> {
  const root = postcss.parse(readFileSync(sheet, 'utf8'));
  const out: Record<string, string> = {};
  root.walkRules((rule: Rule) => {
    if (rule.selector.trim() !== selector || layoutOf(rule) !== layout) return;
    rule.walkDecls((d) => {
      out[d.prop] = d.value.trim();
    });
  });
  return out;
}

describe('the compose destination picker on desktop', () => {
  it('keeps the row at its content width and wraps pills above when narrow', () => {
    const row = declarationsOf(ROW, 'any');
    expect(row['width']).toBeUndefined();
    expect(row['align-self']).toBeUndefined();
    expect(row['flex-wrap']).toBe('wrap-reverse');

    const stacked = declarationsOf(`${ROW}[data-stacked="true"]`, 'any');
    expect(stacked['flex-direction']).toBe('column');
    expect(stacked['flex-wrap']).toBe('nowrap');
    expect(stacked['align-items']).toBe('flex-start');
    expect(declarationsOf(`${ROW}[data-stacked="true"] .compose-destination-picker`, 'any')['max-width']).toBe('100%');
  });

  it('does not grow the picker or its trigger', () => {
    expect(declarationsOf(PICKER, 'any')['flex']).toBeUndefined();
    expect(declarationsOf(TRIGGER, 'any')['width']).toBeUndefined();
  });

  it('matches the dropdown and coding-agent segmented toggle to one shared height so row padding never shifts', () => {
    const row = declarationsOf(ROW, 'any');
    expect(row['--compose-destination-control-height']).toBe('1.5rem');
    expect(row['--compose-toggle-track-padding']).toBe('0.125rem');

    const trigger = declarationsOf(TRIGGER, 'any');
    expect(trigger['height']).toBe('var(--compose-destination-control-height)');

    const segmented = declarationsOf('.compose-coding-agent-pills > .segmented-control', 'any');
    expect(segmented['height']).toBe('var(--compose-destination-control-height)');
    expect(segmented['padding']).toBe('var(--compose-toggle-track-padding)');
    expect(segmented['--coding-agent-pill-height']).toBe(
      'calc(var(--compose-destination-control-height) - 2 * var(--compose-toggle-track-padding))',
    );
  });
});

describe('the compose destination picker on a phone', () => {
  it('stretches the row to the wrapper\'s full width', () => {
    const row = declarationsOf(ROW, 'phone');
    expect(row['width']).toBe('100%');
    expect(row['align-self']).toBe('stretch');
  });

  it('grows the picker to fill the row instead of its label width', () => {
    expect(declarationsOf(PICKER, 'phone')['flex']).toBe('1 1 auto');
    expect(declarationsOf(`${ROW}[data-stacked="true"] .compose-destination-picker`, 'phone')['width']).toBe('100%');
  });

  it('stretches the trigger button to fill the picker', () => {
    expect(declarationsOf(TRIGGER, 'phone')['width']).toBe('100%');
  });

  it('places the coding-agent pills in their own scrollable flex row with focus-ring room', () => {
    const pills = declarationsOf('.compose-coding-agent-pills', 'any');
    expect(pills['display']).toBe('flex');
    expect(pills['overflow-x']).toBe('auto');
    expect(pills['padding']).toContain('var(--focus-ring-width)');
  });

  it('sizes the composer toggle and dropdown to the shared touch control height, with no face of its own', () => {
    const row = declarationsOf(ROW, 'touch');
    expect(row['--compose-destination-control-height']).toBe('var(--touch-control-height)');
    expect(row['--compose-toggle-track-padding']).toBe('0.1875rem');

    const trigger = declarationsOf(TRIGGER, 'phone');
    expect(trigger['font-size']).toBeUndefined();
    expect(trigger['padding']).toBeUndefined();

    const segmented = declarationsOf('.compose-coding-agent-pills > .segmented-control', 'phone');
    expect(segmented['--coding-agent-pill-icon']).toBe('var(--icon-size-md)');
  });
});

describe('chat icon controls on a phone', () => {
  it('keeps reaction-row buttons at desktop spacing on a phone and reaches the tap target through hit-slop', () => {
    expect(declarationsOf('.reaction-row', 'phone', REACTIONS_CSS)['--reaction-button']).toBeUndefined();
    expect(declarationsOf('.reaction-row .queued-message-actions', 'phone', REACTIONS_CSS)).toEqual({});
    const btn = declarationsOf('.reaction-row .icon-btn.inline-icon', 'any', REACTIONS_CSS);
    expect(btn['width']).toBe('var(--reaction-button)');
    expect(btn['height']).toBe('var(--reaction-button)');

    const slop = declarationsOf('.reaction-row .icon-btn.inline-icon::before', 'phone', REACTIONS_CSS);
    expect(slop['inset']).toBe('min(0rem, calc((100% - var(--icon-tap-target)) / 2))');

    const root = postcss.parse(readFileSync(REACTIONS_CSS, 'utf8'));
    const phoneRules: Array<{ selector: string; right?: string; left?: string }> = [];
    root.walkRules((rule: Rule) => {
      if (layoutOf(rule) !== 'phone') return;
      let right: string | undefined;
      let left: string | undefined;
      rule.walkDecls((d) => {
        if (d.prop === 'right') right = d.value.trim();
        if (d.prop === 'left') left = d.value.trim();
      });
      if (right || left) phoneRules.push({ selector: rule.selector, right, left });
    });
    expect(phoneRules.some(r => r.right === 'calc(-0.5 * var(--reaction-gap))')).toBe(true);
    expect(phoneRules.some(r => r.left === 'calc(-0.5 * var(--reaction-gap))')).toBe(true);
  });

  it('scales turn controls to 1.125rem glyphs in a uniform pressed chip centred on the turn-header line on a phone', () => {
    const controls = declarationsOf('.turn-controls', 'phone');
    expect(controls['height']).toBe('var(--turn-header-line)');
    expect(controls['margin-left']).toBe('0');

    const btn = declarationsOf('.turn-controls .icon-btn', 'phone');
    expect(btn['padding']).toBe('0.1875rem');

    const baseBtn = declarationsOf('.turn-controls .icon-btn', 'any');
    expect(baseBtn['padding']).toBe('0.125rem');

    const svg = declarationsOf('.turn-controls .icon-btn svg', 'phone');
    expect(svg['width']).toBe('1.125rem');
    expect(svg['height']).toBe('1.125rem');
  });
});
