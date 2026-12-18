import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';

import { cssRules } from './css-rule-helpers';

const here = dirname(fileURLToPath(import.meta.url));
const RULES = cssRules(readFileSync(resolve(here, '../drawer.css'), 'utf8'));
const VAR = '--thread-row-action-width';
const LAYOUTS = ['@media (--desktop-layout)', '@media (--phone-layout)'];

function widthOf(sel: string, atRules: string) {
  const found = RULES.filter(r => r.selector === sel && r.atRules === atRules && r.props.has('width'));
  expect(found, `no width rule "${sel}" under "${atRules || 'top level'}"`).toHaveLength(1);
  return found[0].props.get('width');
}

describe('the drawer row agent mark', () => {
  it('is as wide as the last action button, with its glyph centred', () => {
    expect(widthOf('.thread-row-agent', '')).toBe(`var(${VAR})`);
    const mark = RULES.find(r => r.selector === '.thread-row-agent' && r.atRules === '')!;
    expect(mark.props.get('justify-content')).toBe('center');
    for (const layout of LAYOUTS) {
      expect(widthOf('.thread-row-actions .icon-btn.header-icon', layout)).toBe(`var(${VAR})`);
    }
  });

  it('keeps every glyph at the same size when the action column is narrow', () => {
    const svg = RULES.find(r => r.selector === '.thread-row-agent svg')!;
    expect(svg.props.get('flex-shrink')).toBe('0');
  });

  it('takes its width from the row in every layout', () => {
    for (const layout of LAYOUTS) {
      const set = RULES.filter(r => r.selector === '.thread-row' && r.atRules === layout && r.props.has(VAR));
      expect(set, `no ${VAR} on .thread-row under ${layout}`).toHaveLength(1);
    }
  });

  it('lays multiple agent marks out horizontally with the last centred under the action', () => {
    const row = RULES.find(r => r.selector === '.thread-row-agents' && r.atRules === '')!;
    expect(row.props.get('flex-direction')).toBe('row');
    expect(row.props.get('padding-right')).toBe(`calc((var(${VAR}) - var(--icon-size-sm)) / 2)`);
    const item = RULES.find(r => r.selector === '.thread-row-agents > .thread-row-agent' && r.atRules === '')!;
    expect(item.props.get('width')).toBe('var(--icon-size-sm)');
  });
});
