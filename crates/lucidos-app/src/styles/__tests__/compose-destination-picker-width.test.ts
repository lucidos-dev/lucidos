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

const ROW = '.compose-destination-row';
const PICKER = '.compose-destination-row .compose-destination-picker';
const TRIGGER = '.compose-destination-row .compose-destination-picker .dropdown-trigger';

type Layout = 'any' | 'phone';

function layoutOf(rule: Rule): Layout | 'other' {
  const parent = rule.parent;
  if (parent?.type === 'root') return 'any';
  if (parent?.type === 'atrule' && (parent as AtRule).params.trim() === '(--phone-layout)') return 'phone';
  return 'other';
}

function declarationsOf(selector: string, layout: Layout): Record<string, string> {
  const root = postcss.parse(readFileSync(INPUT_CSS, 'utf8'));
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
});
