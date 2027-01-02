import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';

import { block, cssRules, decl, ENGINE_SERVED_CSS, REPO_ROOT, styleSheetPaths } from './css-rule-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const stylesRoot: string = resolve(here, '..');
const sharedCss = readFileSync(resolve(here, '../global/shared-components.css'), 'utf-8');
const hostCss = readFileSync(resolve(here, '../global/host-components.css'), 'utf-8');
const baseCss = readFileSync(resolve(here, '../global/base.css'), 'utf-8');
const componentsCss = readFileSync(resolve(here, '../components.css'), 'utf-8');
const surfaceCss = readFileSync(resolve(here, '../global/surface.css'), 'utf-8');
const iframeCss = readFileSync(resolve(REPO_ROOT, 'crates/lucidos-api/src/api/sdk_iframe.css'), 'utf-8');
const toastTsx = readFileSync(resolve(here, '../../components/shared/Toast.tsx'), 'utf-8');
const confirmTsx = readFileSync(resolve(here, '../../components/shared/ConfirmDialog.tsx'), 'utf-8');

describe('buttons keep their text inside their box', () => {
  it('wraps long labels inside .action-btn without clipping its touch hit-slop', () => {
    const rule = block(sharedCss, '.action-btn {');
    expect(decl(rule, 'max-width')).toBe('100%');
    expect(decl(rule, 'white-space')).toBe('normal');
    expect(decl(rule, 'overflow-wrap')).toBe('break-word');
    expect(
      decl(rule, 'overflow'),
      'overflow: hidden on .action-btn clips the ::before touch hit-slop',
    ).toBeNull();
  });

  it('never sets an explicit min-width on .action-btn, so a squeezed row cannot split a word', () => {
    const allSheets = [
      ...styleSheetPaths(stylesRoot),
      ...ENGINE_SERVED_CSS.map((p) => resolve(REPO_ROOT, p)),
    ];
    const offenders: string[] = [];
    for (const file of allSheets) {
      for (const rule of cssRules(readFileSync(file, 'utf-8'))) {
        if (rule.props.has('min-width') && rule.selector.includes('.action-btn')) {
          offenders.push(`${file}: ${rule.selector}`);
        }
      }
    }
    expect(offenders).toEqual([]);
  });

  it('never re-introduces white-space: nowrap on .action-btn in any stylesheet', () => {
    const allSheets = [
      ...styleSheetPaths(stylesRoot),
      ...ENGINE_SERVED_CSS.map((p) => resolve(REPO_ROOT, p)),
    ];
    const offenders: string[] = [];
    for (const file of allSheets) {
      for (const rule of cssRules(readFileSync(file, 'utf-8'))) {
        if (rule.props.get('white-space') !== 'nowrap') continue;
        if (rule.selector.includes('.action-btn')) {
          offenders.push(`${file}: ${rule.selector}`);
        }
      }
    }
    expect(offenders).toEqual([]);
  });

  it('keeps fixed-height .action-slot labels single-line and ellipsized on the inner span', () => {
    const rule = block(hostCss, '.action-slot-label {');
    expect(decl(rule, 'white-space')).toBe('nowrap');
    expect(decl(rule, 'overflow')).toBe('hidden');
    expect(decl(rule, 'text-overflow')).toBe('ellipsis');
  });

  it('bounds .dropdown-trigger and ellipsizes its inner sizer label', () => {
    expect(decl(block(sharedCss, '.dropdown-trigger {'), 'max-width')).toBe('100%');
    expect(decl(block(sharedCss, '.dropdown-sizer {'), 'min-width')).toBe('0');
    const first = block(sharedCss, '.dropdown-sizer > :first-child {');
    expect(decl(first, 'overflow')).toBe('hidden');
    expect(decl(first, 'text-overflow')).toBe('ellipsis');
  });

  it('breaks unbreakable tokens inside native buttons in both host and app frames', () => {
    const hostButton = cssRules(baseCss).find(
      (r) => r.selector === 'button' && r.props.has('overflow-wrap'),
    );
    expect(hostButton?.props.get('overflow-wrap')).toBe('break-word');
    const iframeButton = cssRules(iframeCss).find(
      (r) => r.selector === 'button' && r.props.has('overflow-wrap'),
    );
    expect(iframeButton?.props.get('overflow-wrap')).toBe('break-word');
  });
});

describe('.button-group keeps a row of buttons inside its container', () => {
  it('wraps, so buttons stack instead of overflowing', () => {
    const rule = block(sharedCss, '.button-group {');
    expect(decl(rule, 'display')).toBe('flex');
    expect(
      decl(rule, 'flex-wrap'),
      'without flex-wrap the row overflows its container instead of stacking',
    ).toBe('wrap');
  });

  it('leaves alignment to the consumer', () => {
    expect(decl(block(sharedCss, '.button-group {'), 'justify-content')).toBeNull();
  });

  it('does not carry per-container overflow overrides on .action-btn', () => {
    expect(sharedCss).not.toContain('.button-group > .action-btn');
    expect(surfaceCss).not.toContain('.surface .action-btn');
  });

  it('is the primitive the toast uses, not a copy the toast keeps', () => {
    expect(
      toastTsx,
      'the toast action row must opt into the shared primitive',
    ).toContain('class="toast-actions button-group"');
    const rule = block(componentsCss, '.toast-actions {');
    expect(decl(rule, 'justify-content'), 'the toast owns only its alignment').toBe('flex-end');
    for (const prop of ['display', 'flex-wrap', 'gap']) {
      expect(
        decl(rule, prop),
        `.toast-actions re-declares ${prop}; that belongs to .button-group`,
      ).toBeNull();
    }
  });

  it('bounds the surface foot, where every dialog lays out its buttons', () => {
    expect(
      confirmTsx,
      'ConfirmDialog is the surface that grew the long label',
    ).toContain('class="surface-foot"');
    const rule = block(surfaceCss, '.surface-foot {');
    expect(decl(rule, 'display')).toBe('flex');
    expect(
      decl(rule, 'flex-wrap'),
      'without flex-wrap .surface-foot overflows the dialog instead of stacking',
    ).toBe('wrap');
    expect(decl(rule, 'justify-content')).toBe('flex-end');
  });
});
