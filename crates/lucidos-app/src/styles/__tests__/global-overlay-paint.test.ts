import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import postcss from 'postcss';
import { cssRules, REPO_ROOT, selectorList } from './css-rule-helpers';

const read = (file: string): string => readFileSync(`${REPO_ROOT}/crates/lucidos-app/src/styles/${file}`, 'utf8');
const overlay = cssRules(read('global/modal-overlay.css'));
const shared = cssRules(read('global/shared-components.css'));

function importedStyles(css: string): string[] {
  const imports: string[] = [];
  postcss.parse(css).walkAtRules('import', rule => { imports.push(rule.params.replace(/['"]/g, '')); });
  return imports;
}

describe('host overlay and shared control paint', () => {
  it('imports host controls after the shared controls they extend', () => {
    const imports = importedStyles(read('global.css'));
    const sharedAt = imports.indexOf('./global/shared-components.css');
    expect(sharedAt).toBeGreaterThanOrEqual(0);
    expect(imports.indexOf('./global/host-components.css')).toBeGreaterThan(sharedAt);
  });

  it('replaces the composer theme shadow on focus rather than joining a possibly empty shadow', () => {
    const focused = cssRules(read('panels/previews.css')).find(rule => rule.selector === '.prompt-box:focus-within');
    expect(focused?.props.get('box-shadow')).toBe('var(--focus-ring)');
  });

  it('keeps the overlay anchor and portaled panels clickable while blocking the shell children', () => {
    const open = ':root[data-overlay-open]';
    const pointerSelectors = (value: string) => overlay.filter(rule => rule.props.get('pointer-events') === value)
      .flatMap(rule => selectorList(rule.selector)).filter(selector => selector.startsWith(open));
    expect(pointerSelectors('none')).toEqual([`${open} .app-shell > *`]);
    expect(pointerSelectors('auto')).toEqual(expect.arrayContaining(
      ['panel', 'anchor', 'layer'].map(target => `${open} [data-overlay-${target}]`),
    ));
  });

  it('inverts the shimmer gradient without resetting its animation or background size', () => {
    const shimmer = overlay.find(rule => rule.selector === '.running-shimmer');
    const inverted = overlay.find(rule => rule.selector === '.running-shimmer-invert');
    expect(shimmer?.props.get('background-size')).toBe('200% 100%');
    expect(shimmer?.props.get('animation')).toContain('running-shimmer');
    expect(inverted?.props.get('background-image')).toContain('linear-gradient(');
    for (const prop of ['background', 'background-size', 'animation']) expect(inverted?.props.has(prop)).toBe(false);
  });

  it('keeps an unpicked pill at its normal fill even over the frame’s button hover rule', () => {
    const normal = shared.find(rule => rule.selector === '.pill-bar-btn');
    const hover = shared.find(rule => rule.atRules === '@media (hover: hover)' && rule.selector.startsWith('.pill-bar-btn:hover:not('));
    expect(normal?.props.get('background')).toBeTruthy();
    expect(hover?.props.get('background')).toBe(normal?.props.get('background'));
  });

  it('lets list-row fields shrink without clipping their focus rings', () => {
    const info = shared.find(rule => rule.selector === '.list-row-info');
    expect(info?.props.get('min-width')).toBe('0');
    for (const prop of ['overflow', 'overflow-x', 'overflow-y']) expect(info?.props.has(prop)).toBe(false);
  });
});
