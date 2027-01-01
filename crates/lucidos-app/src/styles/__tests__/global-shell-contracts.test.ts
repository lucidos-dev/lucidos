import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import { THEME_MODE_BG } from '@lucidos/appearance';
import { cssRules, ENGINE_SERVED_CSS, REPO_ROOT, selectorList } from './css-rule-helpers';

const app = 'crates/lucidos-app';
const read = (path: string): string => readFileSync(`${REPO_ROOT}/${path}`, 'utf8');
const style = (path: string) => cssRules(read(`${app}/src/styles/${path}`));
const base = style('global/base.css');
const host = style('global/host-components.css');
const root = (rules: ReturnType<typeof cssRules>) => rules.find(rule => rule.selector === ':root' && !rule.atRules)?.props;
const tokens = root(base);

function rgb(hex: string | undefined): number[] {
  expect(hex).toMatch(/^#[\da-f]{6}$/i);
  return [1, 3, 5].map(offset => parseInt(hex!.slice(offset, offset + 2), 16));
}

describe('global shell and app-frame contracts', () => {
  it('keeps the light focus wash neutral and lighter than the unpicked option cards', () => {
    const light = base.find(rule => rule.selector === 'html[data-theme-mode="light"]')?.props;
    const glow = rgb(light?.get('--nav-focus-glow'));
    expect(new Set(glow).size).toBe(1);
    const surface = rgb(light?.get('--bg-primary'));
    const option = rgb(light?.get('--bg-tertiary'));
    const shadow = host.find(rule => selectorList(rule.selector).includes('.nav-focus-stuck'))?.props.get('box-shadow');
    const alphaText = shadow?.match(/inset[^,]*color-mix\(in srgb, var\(--nav-focus-glow\) (\d+)%/)?.[1];
    expect(alphaText).toBeDefined();
    const alpha = Number(alphaText) / 100;
    surface.forEach((value, i) => expect(value * (1 - alpha) + glow[i] * alpha).toBeGreaterThan(option[i]));
  });

  it('locks page scrolling on both layouts and prevents desktop scroll chaining', () => {
    const desktop = base.find(rule => rule.selector === 'html' && rule.atRules.includes('--desktop-layout'))?.props;
    const phone = style('mobile.css').find(rule => rule.selector === 'html' && rule.atRules.includes('--phone-layout'))?.props;
    expect(desktop?.get('overflow')).toBe('hidden');
    expect(desktop?.get('overscroll-behavior')).toBe('none');
    expect(phone?.get('overflow')).toBe('hidden');
  });

  it('gives the shell and app frames identical font-size, spacing and control-height tokens', () => {
    const scale = (props: ReturnType<typeof root>) => Object.fromEntries([...props ?? []]
      .filter(([name]) => /^--(?:font-size|space|touch-control)-/.test(name)));
    expect(Object.keys(scale(tokens))).toEqual(expect.arrayContaining(['--font-size-md', '--space-lg', '--touch-control-height']));
    expect(scale(root(cssRules(read(ENGINE_SERVED_CSS[0]))))).toEqual(scale(tokens));
  });

  it('matches the pre-CSS dark background in the boot page and SDK to the dark theme', () => {
    const darkSelector = 'html, html[data-theme-mode="dark"]';
    const fill = base.find(rule => rule.selector === darkSelector)?.props.get('--bg-primary');
    expect(fill).toBe(THEME_MODE_BG.dark);
    expect(cssRules(read(ENGINE_SERVED_CSS[0])).find(rule => rule.selector === darkSelector)?.props.get('--bg-primary')).toBe(fill);
    const index = read(`${app}/index.html`);
    expect(index.match(/data-theme-mode'\) === 'light' \? '#[\da-f]{6}' : '(#[\da-f]{6})'/i)?.[1]).toBe(fill);
    expect(index.match(/background: var\(--bg-primary, (#[\da-f]{6})\)/i)?.[1]).toBe(fill);
  });

  it('stops transitions including pseudo-elements while the theme swaps', () => {
    const swap = base.filter(rule => rule.props.get('transition') === 'none')
      .flatMap(rule => selectorList(rule.selector));
    for (const suffix of ['', '::before', '::after']) expect(swap).toContain(`html[data-theme-swap] *${suffix}`);
  });

  it('aligns the composer and card text by subtracting each surface’s own pixel border', () => {
    const inset = 'var(--turn-surface-inset)';
    const border = '--prompt-box-border-width';
    expect(tokens?.get(inset.slice(4, -1))).toMatch(/\+ 1px\)$/);
    expect(tokens?.get(border)).toMatch(/^\d+px$/);
    const question = style('chat/response.css').find(rule => selectorList(rule.selector).includes('.question-body') && rule.props.has('border'))?.props;
    expect(question?.get('border')).toMatch(/^1px solid /);
    expect(question?.get('padding')).toBe(`calc(${inset} - 1px)`);
    const box = style('panels/previews.css').find(rule => rule.selector === '.prompt-box')?.props;
    expect(box?.get('border')).toContain(`var(${border}) solid`);
    const textarea = style('chat/input-messages.css').find(rule => rule.selector === '.prompt-box .prompt-row .prompt-textarea')?.props;
    expect(textarea?.get('padding-inline')).toBe(`calc(${inset} - var(${border}))`);
  });
});
