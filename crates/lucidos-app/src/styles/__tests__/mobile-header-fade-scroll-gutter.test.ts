import { describe, it, expect } from 'vitest';

import { cssRules, readStyleSheet, selectorList, type CssRule } from './css-rule-helpers';

const GUTTER = 'var(--scrollbar-gutter-width)';
const FADE = '.app-header::after';
const THREADS_FADE = '.app-header[data-mobile-view="threads"]::after';
const CONTENT_FADE = '.app-header[data-mobile-view="content"]::after';
const PHONE_PANE = '.mobile-swipe-pane .content-pane-body';
const GROWING_FRAME = '.mobile-swipe-pane .file-preview-frame:has(';

const mobile = cssRules(readStyleSheet('mobile.css'));
const shell = cssRules(readStyleSheet('panels/shell.css'));

function selectors(rules: CssRule[]): string[] {
  return rules.flatMap(r => selectorList(r.selector));
}

function fadeRules(): CssRule[] {
  return mobile.filter(r => selectorList(r.selector).some(s => s.endsWith('::after') && s.includes('.app-header')));
}

function insetSelectors(): string[] {
  return selectors(fadeRules().filter(r => r.props.get('right') === GUTTER));
}

function hasArgument(s: string, open: number): string | null {
  let depth = 1;
  for (let i = open; i < s.length; i++) {
    if (s[i] === '(') depth++;
    else if (s[i] === ')' && --depth === 0) return i === s.length - 1 ? s.slice(open, i) : null;
  }
  return null;
}

function growingPreviewConditions(): string[] {
  return selectors(mobile.filter(r => r.props.get('height') === 'auto'))
    .filter(s => s.startsWith(GROWING_FRAME))
    .map(s => hasArgument(s, GROWING_FRAME.length))
    .filter((c): c is string => c !== null);
}

function reservingPaneSelectors(rules: CssRule[]): string[] {
  return selectors(rules.filter(r => r.props.get('scrollbar-gutter') === 'stable'))
    .filter(s => s.includes('.content-pane-body:has(> '));
}

function insetFor(reserving: string): string {
  const open = reserving.indexOf(':has(> ');
  const pane = reserving.slice(0, open).replace(/^(\.mobile-swipe-pane )?/, '');
  const child = hasArgument(reserving, open + ':has('.length)!.replace(/^> /, '');
  return `:root:has(.mobile-swipe-pane ${pane} > ${child}) ${CONTENT_FADE}`;
}

describe('the phone header fade and the scrollbar gutter', () => {
  it('spans the full width by default, so a full-bleed app page shows no notch at the right edge', () => {
    const base = fadeRules().find(r => r.selector === FADE && r.props.get('position') === 'absolute');
    expect(base, `no base ${FADE} rule`).toBeDefined();
    expect(base!.atRules).toContain('@media (--phone-layout)');
    expect(base!.props.get('right')).toBe('0');
  });

  it('reserves a stable gutter for every file preview that grows and scrolls the phone pane', () => {
    const growing = growingPreviewConditions();
    expect(growing.length, 'no growing file preview rule in mobile.css').toBeGreaterThan(0);
    expect(reservingPaneSelectors(mobile).sort()).toEqual(
      growing.map(c => `${PHONE_PANE}:has(> .file-preview-frame :is(${c}))`).sort(),
    );
  });

  it('insets exactly over the thread list and every content pane that reserves a gutter', () => {
    const reserving = [...reservingPaneSelectors(shell), ...reservingPaneSelectors(mobile)];
    expect(reserving.length).toBeGreaterThan(1);
    expect(insetSelectors().sort()).toEqual([THREADS_FADE, ...reserving.map(insetFor)].sort());
  });

  it('never insets over the content view unconditionally, where an app page has no scrollbar', () => {
    for (const s of insetSelectors()) {
      if (s.includes('data-mobile-view="content"')) expect(s).toMatch(/^:root:has\(/);
    }
  });
});
