import { describe, it, expect } from 'vitest';
import { cssRules, readStyleSheet } from './css-rule-helpers';

const coarse = '@media (pointer: coarse)';
const chat = cssRules(readStyleSheet('chat/input-messages.css'));
const shared = cssRules(readStyleSheet('global/shared-components.css'));
const touchRule = (rules: typeof chat, selector: string) =>
  rules.find(r => r.selector === selector && r.atRules === coarse)?.props;

describe('turn header toggles on a touch screen', () => {
  it('the shared touch floor they override still exists', () => {
    const floor = touchRule(shared, '.icon-btn:not(.header-icon, .row-icon, .inline-icon, .surface-close)');
    expect(floor?.get('min-height')).toBe('var(--icon-tap-target)');
  });

  it('keep their compact face so the header row stays one line high', () => {
    const face = touchRule(chat, '.turn-controls .icon-btn[data-tone]');
    expect(face?.get('min-height')).toBe('0');
    expect(face?.get('min-width')).toBe('0');
    expect(face?.get('position')).toBe('relative');
  });

  it('reach the full tap target through an invisible hit slop', () => {
    const slop = touchRule(chat, '.turn-controls .icon-btn[data-tone]::before');
    expect(slop?.get('content')).toBe("''");
    expect(slop?.get('position')).toBe('absolute');
    expect(slop?.get('height')).toBe('var(--icon-tap-target)');
  });
});
