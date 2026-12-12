import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
import { block, cssRules, decl, rulesTargeting, selectorList } from './css-rule-helpers';

const here = dirname(fileURLToPath(import.meta.url));
const drawerCss = readFileSync(resolve(here, '../drawer.css'), 'utf8');
const drawerTsx = readFileSync(resolve(here, '../../components/drawer/ThreadDrawer.tsx'), 'utf8');
const iconsTsx = readFileSync(resolve(here, '../../components/shared/icons.tsx'), 'utf8');

const LINE = '--thread-row-title-line';
const MARK = '.thread-status-line > .thread-status';
const ACTIONS = '.thread-row-actions';

function capCentringRule(): Map<string, string> {
  const rules = cssRules(drawerCss).filter(r => selectorList(r.selector).includes(MARK));
  expect(rules.length).toBeGreaterThan(0);
  const shared = rules.find(r => selectorList(r.selector).includes(ACTIONS));
  expect(shared, `no rule names both ${MARK} and ${ACTIONS}`).toBeTruthy();
  return shared!.props;
}

describe('drawer status mark starts the title line', () => {
  it('states the title line height instead of leaving it to font metrics', () => {
    expect(decl(block(drawerCss, '.thread-row {'), LINE)).toBeTruthy();
    expect(decl(block(drawerCss, '.thread-row-title-row {'), 'line-height'))
      .toBe(`var(${LINE})`);
  });

  it('flows inline, centered on half a cap height above the baseline', () => {
    const props = capCentringRule();
    expect(props.get('display')).toBe('inline-flex');
    expect(props.get('vertical-align')).toBe('middle');
    expect(props.get('height')).toBe('0');
    expect(props.get('margin-bottom')).toBe('calc(1cap - 1ex)');
  });

  it('measures its ex and cap on the title font size', () => {
    expect(decl(block(drawerCss, '.thread-row-title-row {'), 'font-size')).toBe('var(--font-size-md)');
    expect(decl(block(drawerCss, '.thread-row-title {'), 'font-size')).toBeFalsy();
  });

  it('renders inside the title text, before the title, in both row kinds', () => {
    const rows = drawerTsx.split('<span class="thread-row-title-text">').slice(1);
    expect(rows.length).toBe(2);
    for (const row of rows) {
      expect(row.trimStart().startsWith('<span class="thread-status-line"><ThreadStatusIcon')).toBe(true);
    }
    expect(drawerTsx.match(/<ThreadStatusIcon/g)?.length).toBe(2);
  });

  it('takes no room on an idle thread header, while drawer rows reserve a uniform hanging status gutter', () => {
    const idleLine = cssRules(drawerCss).find(r => selectorList(r.selector).includes('.thread-status-line:has(> .thread-status-idle)'));
    expect(idleLine?.props.get('display')).toBe('none');
    const idle = cssRules(drawerCss).find(r => selectorList(r.selector).includes('.thread-status-line > .thread-status-idle'));
    expect(idle?.props.get('display')).toBe('none');

    const row = block(drawerCss, '.thread-row {');
    expect(decl(row, '--thread-status-slot')).toBeTruthy();
    expect(decl(row, '--thread-status-gap')).toBeTruthy();
    expect(decl(row, '--thread-status-gutter')).toBe('calc(var(--thread-status-slot) + var(--thread-status-gap))');

    const rowIdleLine = cssRules(drawerCss).find(r => selectorList(r.selector).includes('.thread-row .thread-status-line:has(> .thread-status-idle)'));
    expect(rowIdleLine?.props.get('display')).toBe('block');
    const rowIdle = cssRules(drawerCss).find(r => selectorList(r.selector).includes('.thread-row .thread-status-line > .thread-status-idle'));
    expect(rowIdle?.props.get('display')).toBe('inline-flex');
    const rowMark = cssRules(drawerCss).find(r => selectorList(r.selector).includes('.thread-row .thread-status-line > .thread-status'));
    expect(rowMark?.props.get('width')).toBe('var(--thread-status-slot)');
    expect(rowMark?.props.get('justify-content')).toBe('center');
    expect(rowMark?.props.get('margin-right')).toBe('var(--thread-status-gap)');

    expect(decl(block(drawerCss, '.thread-row-meta {'), 'padding-left')).toBe('var(--thread-status-gutter)');
    expect(decl(block(drawerCss, '.thread-row-family-line {'), 'padding-left')).toBe('var(--thread-status-gutter)');
  });

  it('keeps wrapped title lines aligned after the status mark in both the drawer and mobile header', () => {
    const drawerTitle = block(drawerCss, '.thread-row-title-text {');
    expect(decl(drawerTitle, 'display')).toBe('flex');
    expect(decl(drawerTitle, 'align-items')).toBe('flex-start');
    const mobileTitle = block(drawerCss, '.mobile-thread-title-row .thread-title-text {');
    expect(decl(mobileTitle, 'display')).toBe('flex');
    expect(decl(mobileTitle, 'align-items')).toBe('flex-start');
    expect(decl(block(drawerCss, '.thread-status-line {'), 'flex-shrink')).toBe('0');
  });

  it('centers the row actions on the same cap height as the mark', () => {
    const offenders = rulesTargeting(drawerCss, 'thread-row-actions')
      .filter(r => ['display', 'height', 'margin-bottom', 'margin-top', 'position'].some(p => r.props.has(p)))
      .filter(r => !selectorList(r.selector).includes(MARK));
    expect(offenders.map(r => `${r.atRules} ${r.selector}`)).toEqual([]);
  });

  it('centers the pin by its body, not by its box', () => {
    expect(iconsTsx).toContain('<path d="M12 17v5" />');
    expect(decl(block(drawerCss, '.thread-row-actions .pin-btn svg {'), 'translate'))
      .toBe('0 calc(100% * 2.5 / 24)');
  });

  it('gives the row actions a title line of their own to sit in', () => {
    const rows = drawerTsx.split('<span class="thread-row-actions">').slice(1);
    expect(rows.length).toBe(1);
    expect(drawerTsx).toContain('<span class="thread-row-actions-line"><span class="thread-row-actions">');
    const line = block(drawerCss, '.thread-row-actions-line {');
    expect(decl(line, 'line-height')).toBeNull();
    expect(decl(line, 'font-size')).toBeNull();
  });

  it('lets no rule pull the mark out of the flow', () => {
    const offenders = rulesTargeting(drawerCss, 'thread-status')
      .filter(r => ['position', 'top', 'left', 'transform'].some(p => r.props.has(p)));
    expect(offenders.map(r => `${r.atRules} ${r.selector}`)).toEqual([]);
  });

  it('keeps the draft chip inside the line it sits on', () => {
    expect(decl(block(drawerCss, '.draft-indicator {'), 'line-height')).toBeTruthy();
  });
});
