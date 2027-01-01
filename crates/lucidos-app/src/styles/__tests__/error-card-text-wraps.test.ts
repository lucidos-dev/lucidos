import { describe, expect, it } from 'vitest';

import { readStyleSheet, rulesTargeting } from './css-rule-helpers';

describe('error card text', () => {
  it('breaks a long URL inside the card', () => {
    const card = rulesTargeting(readStyleSheet('chat/response.css'), 'exchange-error')
      .find((rule) => rule.selector.trim() === '.exchange-error');
    expect(card?.props.get('overflow-wrap')).toBe('anywhere');
  });
});
