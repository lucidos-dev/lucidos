import { describe, it, expect } from 'vitest';
import { cssRules, readStyleSheet } from './css-rule-helpers';

const shellRules = cssRules(readStyleSheet('panels/shell.css'));
const paneHeaderRules = shellRules.filter(
  r => r.atRules === '' && (r.selector === '.pane-header' || r.selector === 'html[data-theme-mode="light"] .pane-header'),
);

describe('the header edge never shrinks the box the header gradient paints over', () => {
  it.each(paneHeaderRules.map(r => [r.selector, r] as const))('%s paints its edge as an inset shadow', (_selector, rule) => {
    expect(rule.props.has('border-bottom'), 'a border shrinks the padding box').toBe(false);
    expect(rule.props.get('box-shadow')).toMatch(/^inset 0 -1px 0 /);
  });

  it('keeps a real border under forced colors, which drop every box-shadow', () => {
    const forced = shellRules.find(r => r.atRules.includes('forced-colors: active') && r.selector === '.pane-header');
    expect(forced?.props.get('border-bottom')).toBe('1px solid CanvasText');
  });
});
