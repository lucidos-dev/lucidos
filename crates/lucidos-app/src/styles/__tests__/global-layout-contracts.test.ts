import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import { cssRules, ENGINE_SERVED_CSS, REPO_ROOT, selectorList } from './css-rule-helpers';

const app = 'crates/lucidos-app';
const sheet = (path: string) => cssRules(readFileSync(`${REPO_ROOT}/${path}`, 'utf8'));
const style = (path: string) => sheet(`${app}/src/styles/${path}`);
const base = style('global/base.css');
const popover = style('global/anchored-popover.css');
const frame = sheet(ENGINE_SERVED_CSS[0]);
const dark = 'html, html[data-theme-mode="dark"]';
const light = 'html[data-theme-mode="light"]';

describe('global layout contracts', () => {
  it('caps an anchored popover to its measured width and the visible height above its anchor', () => {
    const props = popover.find(rule => rule.selector === '.anchored-popover')?.props;
    expect(props?.get('--anchored-popover-fit')).toMatch(/100vw\s*-/);
    expect(props?.get('max-width')).toBe('var(--anchored-popover-fit)');
    expect(props?.get('max-height')).toMatch(/^min\(.+, calc\(var\(--app-height, 100dvh\) - .+\)\)$/);
  });

  it('aligns the header menu, file search, and Search everywhere to the same header gap', () => {
    for (const [rules, selector, prop] of [
      [style('header-mark.css'), '.brand-menu', 'top'],
      [style('panels/content.css'), '.file-search-overlay', 'padding'],
      [sheet(`${app}/src/components/search/SearchEverywhere.css`), '.modal-overlay.search-everywhere-overlay', '--search-everywhere-top'],
    ] as const) {
      const offsets = rules.filter(rule => rule.selector === selector).flatMap(rule => rule.props.get(prop) ?? []);
      expect(offsets, selector).toContainEqual(expect.stringContaining('calc(var(--app-header-bottom) + var(--header-surface-gap))'));
    }
  });

  it('scopes header gradients to the theme rather than an overriding root rule', () => {
    expect(base.filter(rule => rule.props.has('--header-gradient')).map(rule => rule.selector))
      .toEqual([dark, 'html.ios-pwa[data-theme-mode="dark"]', light]);
    const oled = base.find(rule => rule.selector === 'html.ios-pwa[data-theme-mode="dark"]');
    expect(oled?.props.get('--header-bar-top')).toBeDefined();
    expect(oled?.props.get('--header-bar-bottom')).toBeDefined();
    expect(oled?.props.has('--accent')).toBe(false);
  });

  it('uses the same caution ink for each theme in the shell and app frames', () => {
    for (const selector of [dark, light]) {
      const hostValue = base.find(rule => rule.selector === selector)?.props.get('--accent-yellow');
      expect(hostValue, selector).toBeTruthy();
      expect(frame.find(rule => rule.selector === selector)?.props.get('--accent-yellow')).toBe(hostValue);
    }
  });

  it('places both navigation covers above the app layers', () => {
    const index = readFileSync(`${REPO_ROOT}/${app}/index.html`, 'utf8');
    const splashCss = index.split('/* lucidos-boot-splash-css-start */')[1]?.split('/* lucidos-boot-splash-css-end */')[0] ?? '';
    const covers = cssRules(splashCss);
    const layers = [...(base.find(rule => rule.selector === ':root')?.props ?? [])]
      .filter(([name]) => name.startsWith('--z-') && name !== '--z-tooltip');
    expect(layers.length).toBeGreaterThan(0);
    for (const selector of ['.boot-splash', '.notification-navigation-cover']) {
      const cover = covers.find(rule => selectorList(rule.selector).includes(selector));
      const zIndex = Number(cover?.props.get('z-index'));
      for (const [name, level] of layers) expect(zIndex, `${selector} above ${name}`).toBeGreaterThan(Number(level));
    }
  });

  it('lands desktop and phone deep links below their respective fades', () => {
    const rules = style('chat/response.css');
    for (const [layout, fade] of [['desktop', '--thread-top-fade'], ['phone', '--mobile-title-fade']]) {
      const margin = rules.find(rule => selectorList(rule.selector).includes('.chat-exchange') && rule.atRules.includes(`--${layout}-layout`))?.props.get('scroll-margin-top');
      expect(margin ?? '').toContain(`var(${fade}) + var(--deep-link-focus-gap)`);
    }
  });

  it('supplies a fallback when a shared control reads a host-only color', () => {
    const hostOnly = /var\(\s*--(?:accent-notable|nav-focus-glow)\s*\)/;
    for (const { selector, props } of style('global/shared-components.css')) {
      for (const value of props.values()) expect(value, selector).not.toMatch(hostOnly);
    }
  });
});
