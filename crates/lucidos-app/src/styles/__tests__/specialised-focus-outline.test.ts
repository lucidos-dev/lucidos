import { describe, expect, it } from 'vitest';
import { cssRules, readStyleSheet, selectorList } from './css-rule-helpers';

const focusCases = [
  { sheet: 'chat/widgets.css', selector: '.inline-widget:focus-visible', inset: false },
  { sheet: 'components.css', selector: '.file-preview-modal-body:focus-visible', inset: true },
  { sheet: 'drawer.css', selector: '.family-disclosure:focus-visible', inset: false },
  { sheet: 'panels/content.css', selector: '.repo-preview-split-divider:focus-visible', inset: false },
  { sheet: 'panels/previews.css', selector: '.prompt-box:focus-within', inset: false },
  { sheet: 'settings/base.css', selector: '.settings-nav-row:focus-visible', inset: false },
  { sheet: 'settings/summary-tree-browser.css', selector: '.tree-line:focus-visible', inset: false },
];

function focusDeclarations(sheet: string, selector: string): Map<string, string> {
  const rule = cssRules(readStyleSheet(sheet)).find(rule => !rule.atRules && selectorList(rule.selector).includes(selector));
  if (!rule) throw new Error(`Missing ${selector} in ${sheet}`);
  return rule.props;
}

describe('focus indicators that survive forced colors', () => {
  it.each(focusCases)('$selector has an outline independent of its shadow', ({ sheet, selector, inset }) => {
    const props = focusDeclarations(sheet, selector);
    const [width, style, color] = (props.get('outline') ?? '').split(' ');
    expect(Number.parseFloat(width)).toBeGreaterThan(0);
    expect(style).toBe('solid');
    expect(color).toBe('transparent');
    expect(props.get('box-shadow')).toBe(inset ? 'inset var(--focus-ring)' : 'var(--focus-ring)');
    if (inset) {
      expect(props.get('outline-offset')).toBe(`-${width}`);
    }
  });

  it('changes only the composer border color so focus does not move its content', () => {
    const props = focusDeclarations('panels/previews.css', '.prompt-box:focus-within');
    expect(props.get('border-color')).toBe('transparent');
    expect([...props.keys()].filter(prop => /^border(?:-|$)/.test(prop))).toEqual(['border-color']);
  });
});
