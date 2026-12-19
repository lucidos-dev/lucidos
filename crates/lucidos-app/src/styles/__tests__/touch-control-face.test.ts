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
