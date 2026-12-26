import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import postcss, { type AtRule } from 'postcss';
import { cssRules, selectorList } from './css-rule-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const drawerCss = readFileSync(resolve(here, '..', 'drawer.css'), 'utf-8');
const drawer = cssRules(drawerCss);

const rule = (selector: string) => drawer.find(r => selectorList(r.selector).includes(selector));

describe('running ongoing tile label sweeps on the compositor', () => {
  it('fits the label box to its text width', () => {
    const label = rule('.ongoing-tile-label');
    expect(label?.props.get('align-self')).toBe('flex-start');
    expect(label?.props.get('max-width')).toBe('100%');
  });

  it('moves a mask and counter-translates its text over a static label', () => {
    const running = rule('.ongoing-tile-label-running');
    expect(running?.props.get('color')).toBe('var(--text-muted)');
    expect(running?.props.has('animation')).toBe(false);
    const mask = rule('.ongoing-tile-glint');
    const copy = rule('.ongoing-tile-glint::before');
    expect(mask?.props.get('mask-image')).toContain('linear-gradient');
    expect(mask?.props.get('animation')).toContain('ongoing-tile-sweep');
    expect(copy?.props.get('content')).toBe('attr(data-label)');
    expect(copy?.props.get('color')).toBe('var(--text-primary)');
    expect(copy?.props.get('animation')).toBe('inherit');
    expect(copy?.props.get('animation-direction')).toBe('reverse');

    const props = new Set<string>();
    postcss.parse(drawerCss).walkAtRules('keyframes', (at: AtRule) => {
      if (at.params === 'ongoing-tile-sweep') {
        at.walkDecls((d) => { props.add(d.prop); });
      }
    });
    expect([...props]).toEqual(['transform']);
  });

  it('shows plain primary text under reduced motion', () => {
    const reduced = rule(':root[data-motion="reduce"] .ongoing-tile-label-running');
    expect(reduced?.props.get('color')).toBe('var(--text-primary)');
    const mask = rule(':root[data-motion="reduce"] .ongoing-tile-glint');
    expect(mask?.props.get('animation')).toBe('none');
    expect(mask?.props.get('display')).toBe('none');
  });
});
