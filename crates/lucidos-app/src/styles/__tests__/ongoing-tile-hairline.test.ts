import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import { cssRules } from './css-rule-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const drawer = cssRules(readFileSync(resolve(here, '..', 'drawer.css'), 'utf-8'));

const rule = (selector: string, atRules = '') =>
  drawer.find(r => r.selector === selector && r.atRules === atRules);

describe('ongoing tile hairlines use antialiased inset box-shadow instead of CSS border', () => {
  it('draws the tile perimeter with inset box-shadow so rounded corners stay even', () => {
    const base = rule('.ongoing-tile');
    const selected = rule('.ongoing-tile-selected');
    const selectedLight = rule('html[data-theme-mode="light"] .ongoing-tile-selected');
    const unseen = rule('.ongoing-tile-unseen:not(.ongoing-tile-selected, .ongoing-tile-highlighted)');

    expect(base?.props.get('border')).toBeUndefined();
    expect(base?.props.get('box-shadow')).toMatch(/^inset 0 0 0 1px /);
    expect(selected?.props.get('border-color')).toBeUndefined();
    expect(selected?.props.get('box-shadow')).toBe(
      'inset 0 0 0 2px color-mix(in srgb, var(--accent) 70%, transparent), var(--shadow-md)'
    );
    expect(selectedLight?.props.get('box-shadow')).toBeUndefined();
    expect(selectedLight?.props.get('color')).toBe('var(--text-primary)');
    expect(unseen?.props.get('border-color')).toBeUndefined();
    expect(unseen?.props.get('box-shadow')).toMatch(/^inset 0 0 0 1px /);
  });

  it('draws the unseen Blocked pulse outline on ::after with inset: 0 and inset box-shadow', () => {
    const outline = rule('.ongoing-tile-unseen:not(.ongoing-tile-highlighted)::after');

    expect(outline?.props.get('inset')).toBe('0');
    expect(outline?.props.get('border-radius')).toBe('inherit');
    expect(outline?.props.get('border')).toBeUndefined();
    expect(outline?.props.get('box-shadow')).toBe('inset 0 0 0 var(--blocked-tile-outline-width) var(--accent-notable)');
  });

  it('restores borders in forced-colors mode where box-shadow is stripped', () => {
    const forced = '@media (forced-colors: active)';
    expect(rule('.ongoing-tile', forced)?.props.get('border')).toBe('1px solid CanvasText');
    expect(rule('.ongoing-tile-selected', forced)?.props.get('border-color')).toBe('Highlight');
    expect(rule('.ongoing-tile-unseen:not(.ongoing-tile-highlighted)::after', forced)?.props.get('border'))
      .toBe('var(--blocked-tile-outline-width) solid Highlight');
  });
});
