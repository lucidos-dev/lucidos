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

  it('renders both ThreadHarnessBadge and ComposeDestinationRow through CodingAgentPill', () => {
    const threadTitle = readFileSync(resolve(SRC, 'components/chat/ThreadTitle.tsx'), 'utf-8');
    const composeRow = readFileSync(resolve(SRC, 'components/chat/ComposeDestinationRow.tsx'), 'utf-8');
    expect(threadTitle).toContain('<CodingAgentPill');
    expect(composeRow).toContain('<CodingAgentPill');
  });

  it('distinguishes the active coding-agent pill in forced-colors mode', () => {
    const hostCss = readFileSync(resolve(SRC, HOST_COMPONENTS), 'utf-8');
    const forcedRule = cssRules(hostCss).find(
      r => r.atRules === '@media (forced-colors: active)' && r.selector.includes('button.coding-agent-pill[aria-pressed="true"]'),
    );
    expect(forcedRule?.props.get('forced-color-adjust')).toBe('none');
    expect(forcedRule?.props.get('background')).toBe('SelectedItem');
    expect(forcedRule?.props.get('color')).toBe('SelectedItemText');
  });
});
