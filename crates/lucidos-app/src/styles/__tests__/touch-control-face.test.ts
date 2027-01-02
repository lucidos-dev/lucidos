import { describe, it, expect } from 'vitest';
import { cssRules, ENGINE_SERVED_CSS, readStyleSheet, REPO_ROOT, selectorList, styleSheetPaths } from './css-rule-helpers';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';

const coarse = '@media (pointer: coarse)';
const faces = ['.action-btn', '.dropdown-trigger', '.icon-btn'];
const sheets = ['global/shared-components.css', 'global/host-components.css', 'chat/input-messages.css', 'mobile.css'];
const hostTouchRules = sheets.slice(1).flatMap(name => cssRules(readStyleSheet(name))).filter(r => r.atRules === coarse);
const shared = cssRules(readStyleSheet('global/shared-components.css'));
const textInput = cssRules(readStyleSheet('global/text-input.css'));
const iframe = cssRules(readFileSync(`${REPO_ROOT}/${ENGINE_SERVED_CSS[0]}`, 'utf8'));
const slopSelector = ':where(.action-btn, .dropdown-trigger, .icon-btn:not(.header-icon, .row-icon, .inline-icon))';

function coarseProps(rules: ReturnType<typeof cssRules>, selector: string) {
  const matches = rules.filter(r => r.atRules === coarse && selectorList(r.selector).includes(selector));
  return matches.length ? new Map(matches.flatMap(r => [...r.props])) : undefined;
}

describe('shared controls on a touch screen', () => {
  it('give buttons, dropdowns, segmented toggles, pill bars, search fields and text inputs one touch face in the host and in apps', () => {
    for (const selector of [
      '.action-btn',
      '.dropdown-trigger',
      '.segmented-control:not(.segmented-control-vertical)',
      '.pill-bar > .pill-bar-btn',
      '.search-field',
    ]) {
      expect(coarseProps(shared, selector)?.get('min-height'), selector).toBe('var(--touch-control-height)');
    }
    for (const selector of [
      '.action-btn',
      '.dropdown-trigger',
      '.dropdown-option',
      '.segmented-btn',
      '.pill-bar > .pill-bar-btn',
      '.search-field-input',
    ]) {
      expect(coarseProps(shared, selector)?.get('font-size'), selector).toBe('var(--font-size-md)');
    }
    const segBtn = coarseProps(shared, '.segmented-control:not(.segmented-control-vertical) > .segmented-btn');
    expect(segBtn?.get('min-height')).toBe('calc(var(--touch-control-height) - 2 * var(--segmented-track-padding))');
    expect(coarseProps(textInput, '.text-input:where(:not(textarea))')?.get('min-height')).toBe('var(--touch-control-height)');
    expect(coarseProps(textInput, '.text-input:where(:not(textarea))')?.get('font-size')).toBe('var(--font-size-md)');
    expect(coarseProps(iframe, 'select')?.get('min-height')).toBe('var(--touch-control-height)');
    for (const rule of hostTouchRules) {
      if (rule.selector.includes('::')) continue;
      if (!faces.some(face => rule.selector.includes(face))) continue;
      for (const prop of ['min-height', 'height', 'font-size', 'padding']) {
        expect(rule.props.has(prop), `${rule.selector} restyles the shared touch face`).toBe(false);
      }
    }
  });

  it('sit in slots that grow with them, never in a fixed height', () => {
    const roomy = new Map([
      ['.app-row .list-row-actions', 'holds icon buttons, which draw no face'],
      ['.list-section-actions', 'its own padding holds the button'],
      ['.thread-row-actions', 'holds icon buttons in a line of no height'],
      ['.turn-controls', 'holds icon buttons sized to the turn header'],
    ]);
    const slot = /\.[\w-]*(?:actions|controls|buttons)$/;
    const fixed = styleSheetPaths(`${REPO_ROOT}/crates/lucidos-app/src/styles`)
      .flatMap(path => cssRules(readFileSync(path, 'utf8')))
      .filter(r => ['height', 'max-height'].some(p => r.props.has(p) && !/^(auto|none|100%|(min|max|fit)-content)$/.test(r.props.get(p)!)))
      .flatMap(r => selectorList(r.selector))
      .filter(s => slot.test(s));
    expect([...new Set(fixed)].sort()).toEqual([...roomy.keys()].sort());
  });

  it('reach the tap height through an invisible hit slop that never spills onto a row neighbour', () => {
    const face = shared.find(r => r.selector === slopSelector && r.atRules === coarse)?.props;
    expect(face?.get('position')).toBe('relative');
    const slop = shared.find(r => r.selector === `${slopSelector}::before` && r.atRules === coarse)?.props;
    expect(slop?.get('content')).toBe("''");
    expect(slop?.get('position')).toBe('absolute');
    expect(slop?.get('inset')).toBeUndefined();
    expect(slop?.get('inset-inline')).toBe('0');
    expect(slop?.get('inset-block')).toBe('min(0rem, calc((100% - var(--icon-tap-target)) / 2))');
  });
});

describe('the phone layout reaches the full touch target', () => {
  const phone = '@media (--phone-layout)';
  const every = ['global/base.css', ...sheets].flatMap(name => cssRules(readStyleSheet(name)));
  const host = cssRules(readStyleSheet('global/host-components.css')).filter(r => r.atRules === phone);
  const reach = host.find(r => r.selector.includes('.toggle-switch') && r.selector.endsWith('::before'));

  it('raises the one token to 44px and leaves every other layout at 2.25rem', () => {
    const targets = every.filter(r => r.props.has('--icon-tap-target'));
    expect(targets.map(r => [r.atRules, r.selector, r.props.get('--icon-tap-target')])).toEqual([
      ['', ':root', '2.25rem'],
      [phone, ':root', 'max(2.25rem, 44px)'],
    ]);
  });

  it('sizes the reach of every shared control from the token, on both axes', () => {
    for (const control of [...faces, '.toggle-switch', '.segmented-btn', '.pill-bar-btn']) {
      expect(reach?.selector, control).toContain(control);
    }
    expect(reach?.props.get('inset')).toBe('min(0rem, calc((100% - var(--icon-tap-target)) / 2))');
  });

  it('draws the floating buttons as big as Send, and sizes rows from one token', () => {
    const root = every.find(r => r.selector === ':root' && r.atRules === phone)!.props;
    const send = every.find(r => r.atRules === phone && r.props.has('--send-round-size'))?.props.get('--send-round-size');
    expect(send ?? '2.25rem').toBe(root.get('--scroll-chevron-size'));
    expect(root.get('--touch-row-height')).toBe('max(2rem, 32px)');
  });

  it('keeps the memory chart colour inside its thin band', () => {
    const chart = cssRules(readStyleSheet('settings/memory-inspector.css')).filter(r => r.selector.startsWith('.memory-importance-segment'));
    expect(chart.find(r => r.atRules === phone)?.props.get('background-clip')).toBe('padding-box');
    const colours = chart.filter(r => /\.(low|medium|high|critical)$/.test(r.selector));
    expect(colours).toHaveLength(4);
    for (const rule of colours) expect(rule.props.has('background'), `${rule.selector} resets background-clip`).toBe(false);
  });

  it('has no second, fixed reach on an action button', () => {
    for (const rule of every.filter(r => /\.action-btn\S*::before/.test(r.selector))) {
      for (const prop of ['inset', 'inset-block', 'top', 'bottom']) {
        const value = rule.props.get(prop);
        if (value !== undefined) expect(value, `${rule.selector} ${prop}`).toContain('var(--icon-tap-target)');
      }
    }
  });

  it('caps phone turn-control vertical reach inside the header margins so it clears wrapped actors and the first step', () => {
    const turnReach = host.find(r => r.selector === '.turn-controls .icon-btn::before')?.props;
    expect(turnReach?.get('top')).toBe('max(-0.1875rem, calc((100% - var(--icon-tap-target)) / 2))');
    expect(turnReach?.get('bottom')).toBe('max(-0.3125rem, calc((100% - var(--icon-tap-target)) / 2))');
    expect(turnReach?.get('inset-inline')).toBe('0 -0.25rem');
  });
});
