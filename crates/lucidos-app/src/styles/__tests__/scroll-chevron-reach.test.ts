import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';

import { cssRules } from './css-rule-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const styles = (rel: string): string => readFileSync(resolve(here, '..', rel), 'utf-8');

const baseCss = styles('global/base.css');
const mobileCss = styles('mobile.css');
const chevronCss = styles('chat/input-messages.css');

const TOUCH = '@media (pointer: coarse)';
const REACH = '.scroll-to-top::before, .scroll-to-bottom::before, .follow-toggle::before';
const BOTTOM_REACH = '.scroll-to-bottom::before, .follow-toggle::before';
const SURFACE = '.scroll-to-top, .scroll-to-bottom, .follow-toggle';
const CHEVRONS = '.scroll-to-top, .scroll-to-bottom';
const SIDE_BY_SIDE = '.thread-pane:has(.scroll-to-bottom.visible) .follow-toggle';
const SIDE_BY_SIDE_REACH = `${SIDE_BY_SIDE}::before`;

function rule(css: string, selector: string, atRules = ''): Map<string, string> {
  const found = cssRules(css).filter(r => r.selector === selector && r.atRules === atRules);
  expect(found.length, `expected exactly one \`${selector}\` at "${atRules}"`).toBe(1);
  return found[0].props;
}

function rem(value: string | undefined): number {
  expect(value).toMatch(/^[\d.]+rem$/);
  return parseFloat(value!);
}

const baseRoot = (): Map<string, string> => rule(baseCss, ':root');
const touchRoot = (): Map<string, string> => rule(baseCss, ':root', TOUCH);
const reach = (): number => rem(touchRoot().get('--scroll-chevron-reach'));

function resolveBaseRem(value: string | undefined): number {
  if (value && /^var\((--[\w-]+)\)$/.test(value)) {
    const token = /^var\((--[\w-]+)\)$/.exec(value)![1];
    return resolveBaseRem(baseRoot().get(token));
  }
  return rem(value);
}

describe('the scroll chevrons reach past their circle on touch', () => {
  it('make a target of at least 44px, plus a margin, at the 16px root', () => {
    expect(touchRoot().get('--scroll-chevron-size')).toBe('var(--mobile-header-icon-box)');
    const box = rem(rule(mobileCss, ':root').get('--mobile-header-icon-box'));
    const border = /^(\d+)px /.exec(rule(chevronCss, SURFACE).get('border') ?? '')?.[1];
    expect(border, 'the circle\'s border is no longer a px width').toBeDefined();
    expect((box + 2 * reach()) * 16 - 2 * Number(border)).toBeGreaterThan(44);
    const composerGap = resolveBaseRem(baseRoot().get('--scroll-chevron-inset'));
    expect((box + reach() + composerGap) * 16 - 2 * Number(border)).toBeGreaterThan(44);
  });

  it('is a transparent overlay derived from the reach, on touch only', () => {
    const before = rule(chevronCss, REACH, TOUCH);
    expect(before.get('content')).toBe("''");
    expect(before.get('position'), 'absolute, so it moves neither the circle nor the glyph').toBe('absolute');
    expect(before.get('inset')).toBe('calc(-1 * var(--scroll-chevron-reach))');
    expect(before.has('background'), 'the reach is never painted').toBe(false);
    expect(cssRules(chevronCss).filter(r => r.selector.includes('::before') && /scroll-to-|follow-toggle/.test(r.selector))
      .map(r => r.selector))
      .toEqual([REACH, BOTTOM_REACH, '.scroll-to-bottom::before', SIDE_BY_SIDE_REACH, '.compose-empty .follow-toggle::before', '.scroll-to-top::before']);
  });

  it('takes no tap while its chevron is hidden', () => {
    expect(rule(chevronCss, REACH, TOUCH).has('pointer-events')).toBe(false);
    expect(rule(chevronCss, SURFACE).has('pointer-events'), 'the follow toggle always takes taps').toBe(false);
    expect(rule(chevronCss, CHEVRONS).get('pointer-events')).toBe('none');
    expect(rule(chevronCss, '.scroll-to-top.visible, .scroll-to-bottom.visible, .follow-toggle').get('pointer-events'))
      .toBe('auto');
  });

  it('paints, and hit-tests, above the transcript', () => {
    expect(rule(chevronCss, REACH, TOUCH).has('z-index')).toBe(false);
    expect(rule(chevronCss, SURFACE).get('z-index')).toBe('calc(var(--z-float) + 1)');
    const zFloat = Number(rule(baseCss, ':root').get('--z-float'));
    const transcriptZ = Number(rule(mobileCss, '.mobile-swipe-pane .thread-content', '@media (--phone-layout)').get('z-index'));
    expect(zFloat + 1).toBeGreaterThan(transcriptZ);
  });

  it('stops at the gap each button keeps to the chrome beside it', () => {
    expect(rule(chevronCss, '.follow-toggle').get('bottom')).toBe('calc(100% + var(--scroll-chevron-inset))');
    expect(rule(chevronCss, BOTTOM_REACH, TOUCH).get('bottom')).toBe('calc(-1 * var(--scroll-chevron-inset))');
    const upTop = rule(mobileCss, '.mobile-swipe-pane .scroll-to-top', '@media (--phone-layout)').get('top') ?? '';
    const upGap = rem(/\+ ([\d.]+rem)\)$/.exec(upTop)?.[1]);
    expect(reach()).toBeLessThanOrEqual(upGap);
    const phoneTop = rule(chevronCss, '.scroll-to-top::before', '@media (--phone-layout)').get('top') ?? '';
    expect(phoneTop).toBe(`-${upGap}rem`);
  });

  it('shares the composer dropdowns bottom gap and side inset', () => {
    expect(baseRoot().get('--scroll-chevron-inset')).toBe('var(--space-sm)');
    const togglesPad = rule(chevronCss, '.input-toggles-wrapper').get('padding') ?? '';
    expect(togglesPad).toContain('var(--space-sm) var(--composer-control-inset)');
    const rightDecl = rule(chevronCss, SURFACE).get('right') ?? '';
    expect(rightDecl).toContain('var(--composer-control-inset)');
    expect(rightDecl).toContain('var(--turn-body-inset)');
  });

  it('meets, never overlaps, between the down chevron and the follow toggle', () => {
    expect(rule(chevronCss, '.scroll-to-bottom').get('bottom')).toBe('var(--scroll-chevron-inset)');
    expect(rule(chevronCss, SIDE_BY_SIDE).get('transform'))
      .toBe('translateX(calc(-1 * (var(--scroll-chevron-size) + var(--scroll-chevron-stack-gap))))');
    expect(rule(chevronCss, SURFACE).get('border')).toMatch(/^1px /);
    const half = 'calc(-0.5 * var(--scroll-chevron-stack-gap) - 1px)';
    expect(rule(chevronCss, '.scroll-to-bottom::before', TOUCH).get('left')).toBe(half);
    expect(rule(chevronCss, SIDE_BY_SIDE_REACH, TOUCH).get('right')).toBe(half);
  });

  it('keeps each of the pair 44px wide, its far side making up the facing half gap', () => {
    const far = 'calc(-1 * var(--scroll-chevron-pair-far-reach))';
    expect(rule(chevronCss, '.scroll-to-bottom::before', TOUCH).get('right')).toBe(far);
    expect(rule(chevronCss, SIDE_BY_SIDE_REACH, TOUCH).get('left')).toBe(far);
    expect(touchRoot().get('--scroll-chevron-pair-far-reach')?.replace(/\s+/g, ' '))
      .toBe('calc( 1.5 * var(--scroll-chevron-reach) - var(--scroll-chevron-stack-gap) / 2)');
    const gap = rem(baseRoot().get('--scroll-chevron-stack-gap'));
    const box = rem(rule(mobileCss, ':root').get('--mobile-header-icon-box'));
    const border = Number(/^(\d+)px /.exec(rule(chevronCss, SURFACE).get('border') ?? '')?.[1]);
    expect((box + gap / 2 + (1.5 * reach() - gap / 2)) * 16 - 2 * border).toBeGreaterThanOrEqual(44);
    const gutter = resolveBaseRem(baseRoot().get('--space-md'));
    const bodyInset = resolveBaseRem(baseRoot().get('--turn-body-inset'));
    const controlInset = resolveBaseRem(baseRoot().get('--composer-control-inset'));
    const rightInset = gutter + bodyInset + controlInset;
    expect(1.5 * reach() - gap / 2).toBeLessThan(rightInset);
  });
});
