import { describe, it, expect } from 'vitest';
import { cssRules, readStyleSheet } from './css-rule-helpers';

const coarse = '@media (pointer: coarse)';
const faces = ['.action-btn', '.dropdown-trigger', '.icon-btn'];
const sheets = ['global/shared-components.css', 'global/host-components.css', 'chat/input-messages.css', 'mobile.css'];
const touchRules = sheets.flatMap(name => cssRules(readStyleSheet(name))).filter(r => r.atRules === coarse);
const shared = cssRules(readStyleSheet('global/shared-components.css'));
const slopSelector = ':where(.action-btn, .dropdown-trigger, .icon-btn:not(.header-icon, .row-icon, .inline-icon))';

describe('shared controls on a touch screen', () => {
  it('keep their desktop height, with no min-size floor on the face', () => {
    for (const rule of touchRules) {
      if (rule.selector.includes('::')) continue;
      if (!faces.some(face => rule.selector.includes(face))) continue;
      for (const prop of ['min-height', 'min-width']) {
        const value = rule.props.get(prop);
        if (value !== undefined) expect(value, `${rule.selector} ${prop}`).toBe('0');
      }
    }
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
});
