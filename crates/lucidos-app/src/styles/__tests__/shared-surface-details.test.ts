import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import { cssRules, REPO_ROOT, selectorList } from './css-rule-helpers';

const sheet = (file: string) => cssRules(readFileSync(`${REPO_ROOT}/crates/lucidos-app/src/styles/${file}`, 'utf8'));
const shared = sheet('global/shared-components.css');
const props = (rules: ReturnType<typeof sheet>, selector: string, media = '') =>
  rules.find(rule => rule.atRules === media && selectorList(rule.selector).includes(selector))?.props;

describe('shared surface details', () => {
  it('pans wide markdown images without swallowing vertical transcript scroll', () => {
    const wrapper = props(shared, '.markdown-content .image-scroll-wrapper');
    expect(wrapper?.get('overflow-x')).toBe('auto');
    expect(wrapper?.get('overscroll-behavior-x')).toBe('contain');
    for (const prop of ['overscroll-behavior', 'overscroll-behavior-y']) expect(wrapper?.has(prop)).toBe(false);
    expect(props(shared, '.markdown-content .image-scroll-wrapper > img')?.get('max-width')).toBe('none');
  });

  it('avoids nested horizontal scroll containers for images inside markdown tables while keeping stacked mobile cards scrollable', () => {
    const inTable = props(shared, '.markdown-content .table-scroll-wrapper .image-scroll-wrapper');
    expect(inTable?.get('overflow-x')).toBe('visible');
    expect(inTable?.get('overscroll-behavior-x')).toBe('auto');

    const stackedMobile = props(shared, '.markdown-content table[data-stack] .image-scroll-wrapper', '@media (max-width: 768px)');
    expect(stackedMobile?.get('overflow-x')).toBe('auto');
    expect(stackedMobile?.get('overscroll-behavior-x')).toBe('contain');
  });

  it('uses the secondary button class pair to keep the iframe element rule from painting its fill', () => {
    const selector = '.action-btn.action-btn-secondary';
    expect(props(shared, selector)?.get('background-color')).toBe('transparent');
    expect(props(shared, `${selector}:hover`, '@media (hover: hover)')?.get('background-color')).toBe('var(--bg-hover)');
  });

  it('keeps prose ligature settings when an accent link resets its font', () => {
    const link = props(shared, '.accent-link');
    expect(link?.get('font')).toBe('inherit');
    expect(link?.get('font-feature-settings')).toBe('inherit');
    const order = [...link?.keys() ?? []];
    expect(order.indexOf('font-feature-settings')).toBeGreaterThan(order.indexOf('font'));
  });

  it('keeps a dropdown menu above the header but below the modal floor', () => {
    const tokens = props(sheet('global/base.css'), ':root');
    const layer = (name: string) => Number(tokens?.get(`--z-${name}`));
    const zIndex = props(shared, '.dropdown-menu')?.get('z-index');
    expect(zIndex).toMatch(/^calc\(var\(--z-popover\) \+ \d+\)$/);
    const menuLevel = layer('popover') + Number(zIndex?.match(/\+ (\d+)/)?.[1]);
    expect(menuLevel).toBeGreaterThan(layer('control-panel'));
    expect(menuLevel).toBeLessThan(layer('modal'));
  });

  it('puts the permanent gap above the buttons on the fixed surface foot', () => {
    const surface = sheet('global/surface.css');
    expect(props(surface, '.surface-body:has(+ .surface-foot)')?.get('padding-bottom')).toBe('var(--focus-ring-width)');
    expect(props(surface, '.surface-body + .surface-foot')?.get('padding-top')).toBe('calc(var(--surface-inset) - var(--focus-ring-width))');
  });

  it('keeps the progress dialog bottom inset on the frame in every phase', () => {
    const components = sheet('components.css');
    expect(props(components, '.progress-dialog')?.get('padding-bottom')).toBe('var(--surface-inset)');
    for (const section of ['.surface-body', '.surface-foot']) {
      expect(props(components, `.progress-dialog > ${section}:last-child`)?.get('padding-bottom')).toBe('0');
    }
  });

  it.each(['.text-input:focus', '.input-with-action:focus-within', '.dropdown-input-wrap:focus-within'])
    ('draws a flush focus band with a forced-colors outline on %s', selector => {
      const focus = props(sheet('global/text-input.css'), selector);
      expect(focus?.get('border-color')).toBe('transparent');
      expect(focus?.get('outline')).toMatch(/solid transparent$/);
      expect(focus?.get('box-shadow')).toBe('var(--focus-ring)');
    });
});
