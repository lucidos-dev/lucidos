import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import postcss from 'postcss';
import { cssRules, REPO_ROOT } from './css-rule-helpers';

const read = (path: string): string => readFileSync(`${REPO_ROOT}/crates/lucidos-app/src/${path}`, 'utf8');
const hostCss = read('styles/global/host-components.css');
const sharedCss = read('styles/global/shared-components.css');
const host = cssRules(hostCss);
const props = (selector: string) => host.find(rule => rule.selector === selector)?.props;

describe('host component layout', () => {
  it('registers the animated disclosure length outside conditional rules', () => {
    const registrations: string[] = [];
    postcss.parse(sharedCss).walkAtRules('property', rule => {
      if (rule.params === '--disclosure-fade-reach') registrations.push(rule.parent?.type ?? '');
    });
    expect(registrations).toEqual(['root']);
  });

  it('subtracts the safe area from both explainer heights and limits tap reach', () => {
    for (const selector of ['.explainer-popover', '.explainer-popover-wide']) {
      expect(props(selector)?.get('max-height')).toMatch(/var\(--app-height, 100dvh\) - .+ - var\(--safe-area-top\)/);
    }
    expect(props('.explainer-btn::after')?.get('position')).toBe('absolute');
    expect(props('.explainer-btn::after')?.get('inset')).toBe('-0.5rem');
  });

  it('opens the frosted split menu without adding in-flow trim around its button', () => {
    const menu = props('.split-button-menu');
    const frame = props('.split-button.open::before');
    expect(menu?.get('position')).toBe('absolute');
    expect(frame?.get('position')).toBe('absolute');
    expect(menu?.get('backdrop-filter')).toContain('blur(');
    for (const rule of host.filter(rule => rule.selector.endsWith('.split-button.open::before'))) {
      expect([...rule.props.keys()].some(prop => prop.endsWith('backdrop-filter'))).toBe(false);
    }
    for (const rule of host.filter(rule => rule.selector === '.split-button.open')) {
      expect([...rule.props.keys()]).not.toEqual(expect.arrayContaining([expect.stringMatching(/^(padding|border)/)]));
    }
    expect(props('.split-button:has(> .split-button-whole) .split-button-menu')?.get('right')).toBe('0');
    expect(props('.split-button:has(> .split-button-whole).open::before')?.get('content')).toBe('none');
  });

  it('measures overflow menus at their content width, capped to the viewport', () => {
    expect(props('.thread-overflow-menu')?.get('width')).toBe('max-content');
    expect(props('.thread-overflow-menu')?.get('max-width')).toMatch(/^min\(.+, calc\(100vw - .+\)\)$/);
  });

  it('keeps the search outline in forced colors and aligns the results with the shared field inset', () => {
    const field = cssRules(sharedCss).find(rule => rule.selector === '.search-field');
    expect(field?.props.get('border')).toMatch(/solid transparent$/);
    expect(field?.props.get('padding')).toContain('var(--search-field-pad-x)');
    const tabs = cssRules(read('components/search/SearchEverywhere.css')).find(rule => rule.selector === '.search-everywhere-tabs');
    expect(tabs?.props.get('padding-left')).toContain('var(--search-field-pad-x)');
  });

  it('lets a loaded image use its true aspect ratio rather than a stale size hint', () => {
    const image = props('.image-scroll-wrapper > img[data-size-hint]');
    expect(image?.get('aspect-ratio')).toMatch(/^auto var\(--hint-w\) \/ var\(--hint-h\)$/);
    expect(image?.get('object-fit')).toBe('contain');
  });
});
