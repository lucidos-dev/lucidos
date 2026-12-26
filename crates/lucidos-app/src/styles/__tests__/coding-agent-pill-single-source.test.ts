import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, relative, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import { cssRules, styleSheetPaths } from './css-rule-helpers';

const SRC = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const STYLES = resolve(SRC, 'styles');
const HOST_COMPONENTS = 'styles/global/host-components.css';
const VISUAL_PROPS = new Set([
  'background',
  'background-color',
  'border',
  'border-color',
  'border-radius',
  'color',
  'font-family',
  'font-size',
  'font-weight',
  'height',
  'padding',
]);

describe('CodingAgentPill single source of truth', () => {
  it('defines .coding-agent-pill styling only in host-components.css (plus icon flat-look overrides in components.css)', () => {
    const allowed = new Set([HOST_COMPONENTS, 'styles/components.css']);
    const offenders: string[] = [];
    for (const file of styleSheetPaths(STYLES)) {
      const rel = relative(SRC, file);
      if (allowed.has(rel)) continue;
      for (const rule of cssRules(readFileSync(file, 'utf-8'))) {
        if (/\.coding-agent-pill\b/.test(rule.selector)) {
          offenders.push(`${rel}: ${rule.selector}`);
        }
      }
    }
    expect(offenders).toEqual([]);
  });

  it('keeps .thread-harness-badge to layout placement only, with no visual pill restyle', () => {
    const drawerCss = readFileSync(resolve(STYLES, 'drawer.css'), 'utf-8');
    const visualOverrides: string[] = [];
    for (const rule of cssRules(drawerCss)) {
      if (!/\.thread-harness-badge\b/.test(rule.selector)) continue;
      for (const prop of rule.props.keys()) {
        if (VISUAL_PROPS.has(prop)) visualOverrides.push(`${rule.selector} { ${prop} }`);
      }
    }
    expect(visualOverrides).toEqual([]);
  });

  it('right-aligns .thread-harness-badge on desktop and phone and keeps the users button packed beside it', () => {
    const drawerCss = readFileSync(resolve(STYLES, 'drawer.css'), 'utf-8');
    const rules = cssRules(drawerCss);
    const badgeRule = rules.find(r => r.selector === '.thread-harness-badge');
    expect(badgeRule?.props.get('margin-left')).toBe('auto');
    const usersRule = rules.find(r => r.selector === '.thread-harness-badge + .thread-users-button');
    expect(usersRule?.props.get('margin-left')).toBe('0');
  });

  it('pins the mobile badge and users button top-right in a flex trailing cluster aligned with the first title line', () => {
    const drawerCss = readFileSync(resolve(STYLES, 'drawer.css'), 'utf-8');
    const rules = cssRules(drawerCss);
    const barRule = rules.find(r => r.selector === '.mobile-thread-title-bar');
    expect(barRule?.props.get('display')).toBe('flex');
    expect(barRule?.props.get('align-items')).toBe('flex-start');
    const barWithBadge = rules.find(r => r.selector === '.mobile-thread-title-bar:has(.thread-harness-badge)');
    expect(barWithBadge?.props.get('--title-icon-box')).toBe('var(--coding-agent-pill-height)');
    const barWithUsers = rules.find(r => r.selector === '.mobile-thread-title-bar:has(.thread-users-button)');
    expect(barWithUsers?.props.get('--title-icon-box')).toBe('1.75rem');
    const mobileTitle = rules.find(r => r.selector === '.mobile-thread-title-bar .thread-title');
    expect(mobileTitle?.props.get('flex')).toBe('1 1 auto');
    expect(mobileTitle?.props.get('min-width')).toBe('0');
    const trailing = rules.find(r => r.selector === '.mobile-thread-title-trailing');
    expect(trailing?.props.get('position')).toBeUndefined();
    expect(trailing?.props.get('display')).toBe('inline-flex');
    expect(trailing?.props.get('flex')).toBe('0 0 auto');
    expect(trailing?.props.get('align-items')).toBe('center');
    expect(trailing?.props.get('margin-top')).toBe('max(0px, calc((var(--title-line-box) - var(--title-icon-box)) / 2))');
    expect(rules.find(r => r.selector.includes('data-pill-below'))).toBeUndefined();
    expect(rules.find(r => r.selector.includes('thread-title-trailing-spacer'))).toBeUndefined();
    const mobileUsers = rules.find(r => r.selector === '.mobile-thread-title-trailing .thread-users-button');
    expect(mobileUsers?.props.get('align-self')).toBe('center');
    const mobileUsersPointerRestore = rules.find(
      r => r.selector.endsWith('.mobile-thread-title-trailing .thread-users-button') && r.props.get('pointer-events') === 'auto',
    );
    expect(mobileUsersPointerRestore?.selector).toContain(':not([data-keyboard-active])');
    expect(mobileUsersPointerRestore?.selector).toContain(':not([data-overlay-open])');
  });

  it('renders both ThreadHarnessBadge and ComposeDestinationRow through CodingAgentPill', () => {
    const threadTitle = readFileSync(resolve(SRC, 'components/chat/ThreadTitle.tsx'), 'utf-8');
    const composeRow = readFileSync(resolve(SRC, 'components/chat/ComposeDestinationRow.tsx'), 'utf-8');
    expect(threadTitle).toContain('<CodingAgentPill');
    expect(composeRow).toContain('<CodingAgentPill');
  });

  it('distinguishes the active coding-agent pill in forced-colors mode without boxing the chip-less read-only badge', () => {
    const hostCss = readFileSync(resolve(SRC, HOST_COMPONENTS), 'utf-8');
    const rules = cssRules(hostCss);
    const badgeRule = rules.find(
      r => r.atRules === '@media (forced-colors: active)' && r.selector === 'span.coding-agent-pill',
    );
    expect(badgeRule).toBeUndefined();
    const forcedRule = rules.find(
      r => r.atRules === '@media (forced-colors: active)' && r.selector.includes('button.coding-agent-pill[aria-pressed="true"]'),
    );
    expect(forcedRule?.props.get('forced-color-adjust')).toBe('none');
    expect(forcedRule?.props.get('background')).toBe('SelectedItem');
    expect(forcedRule?.props.get('color')).toBe('SelectedItemText');
  });

  it('renders the read-only badge chip-less and keeps pill chrome + segmented-control active styling on buttons', () => {
    const hostCss = readFileSync(resolve(SRC, HOST_COMPONENTS), 'utf-8');
    const rules = cssRules(hostCss);
    const baseRule = rules.find(r => r.atRules === '' && r.selector === '.coding-agent-pill');
    const buttonRule = rules.find(r => r.atRules === '' && r.selector === 'button.coding-agent-pill');
    const activeRule = rules.find(
      r => r.atRules === '' && r.selector.includes('button.coding-agent-pill[aria-pressed="true"]'),
    );
    expect(baseRule?.props.get('border')).toBe('none');
    expect(baseRule?.props.get('background')).toBe('none');
    expect(baseRule?.props.get('padding')).toBe('0');
    expect(baseRule?.props.get('border-radius')).toBeUndefined();
    expect(buttonRule?.props.get('padding')).toBe('0 0.55rem');
    expect(buttonRule?.props.get('border-radius')).toBe('var(--radius-round)');
    expect(buttonRule?.props.get('background')).toBe('none');
    expect(activeRule?.props.get('background')).toBe('var(--bg-secondary)');
    expect(activeRule?.props.get('color')).toBe('var(--text-primary)');
    expect(activeRule?.props.get('font-weight')).toBe('600');
  });

  it('drops the coding-agent name in the thread header on mobile and narrow widths, keeping the icon', () => {
    const drawerCss = readFileSync(resolve(STYLES, 'drawer.css'), 'utf-8');
    const drawerRules = cssRules(drawerCss);
    const desktopHeader = drawerRules.find(r => r.atRules === '' && r.selector === '.thread-view-header');
    const mobileHeader = drawerRules.find(r => r.atRules === '' && r.selector === '.mobile-thread-title-bar');
    expect(desktopHeader?.props.get('container-type')).toBe('inline-size');
    expect(desktopHeader?.props.get('container-name')).toBe('thread-title-bar');
    expect(mobileHeader?.props.get('container-type')).toBe('inline-size');
    expect(mobileHeader?.props.get('container-name')).toBe('thread-title-bar');

    const hostCss = readFileSync(resolve(SRC, HOST_COMPONENTS), 'utf-8');
    const hostRules = cssRules(hostCss);
    const labelSelector = '.coding-agent-pill.thread-harness-badge .coding-agent-pill-label';
    const narrowRule = hostRules.find(
      r => r.atRules === '@container thread-title-bar (max-width: 30rem)' && r.selector === labelSelector,
    );
    const phoneRule = hostRules.find(
      r => r.atRules === '@media (--phone-layout)' && r.selector === labelSelector,
    );
    expect(narrowRule?.props.get('display')).toBe('none');
    expect(phoneRule?.props.get('display')).toBe('none');
  });

  it('insets .thread-harness-badge only when it is the last item, centering under the mobile menu icon and keeping desktop symmetric', () => {
    const hostCss = readFileSync(resolve(SRC, HOST_COMPONENTS), 'utf-8');
    const hostRules = cssRules(hostCss);
    const svgRule = hostRules.find(r => r.atRules === '' && r.selector === '.coding-agent-pill svg');
    expect(svgRule?.props.get('width')).toBe('var(--coding-agent-pill-icon)');
    expect(svgRule?.props.get('height')).toBe('var(--coding-agent-pill-icon)');

    const drawerCss = readFileSync(resolve(STYLES, 'drawer.css'), 'utf-8');
    const drawerRules = cssRules(drawerCss);
    const mobileLastBadge = drawerRules.find(
      r => r.atRules === '' && r.selector === '.mobile-thread-title-trailing .thread-harness-badge:last-child',
    );
    expect(mobileLastBadge?.props.get('margin-right')).toBe(
      'calc((var(--mobile-header-icon-box) - var(--coding-agent-pill-icon)) / 2)',
    );

    const desktopHeader = drawerRules.find(r => r.atRules === '' && r.selector === '.thread-view-header');
    expect(desktopHeader?.props.get('padding')).toBe('0.25rem var(--header-padding-x) 0.25rem 1rem');
    const desktopLastBadge = drawerRules.find(
      r => r.atRules === '' && r.selector === '.thread-view-header > .thread-harness-badge:last-child',
    );
    expect(desktopLastBadge?.props.get('margin-right')).toBe('calc(1rem - var(--header-padding-x))');
  });
});
