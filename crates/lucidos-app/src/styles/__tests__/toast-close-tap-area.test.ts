import { expect, it } from 'vitest';
import { cssRules, decl, readStyleSheet, selectorList } from './css-rule-helpers';

it('anchors the tap area of a one-line toast\'s close button to the button', () => {
  const positions = cssRules(readStyleSheet('components.css'))
    .filter((rule) => selectorList(rule.selector).includes('.toast-inline .toast-close'))
    .map((rule) => decl(rule.body, 'position'))
    .filter((position) => position !== null);
  expect(positions.length).toBeGreaterThan(0);
  expect(positions[positions.length - 1]).toBe('relative');
});
