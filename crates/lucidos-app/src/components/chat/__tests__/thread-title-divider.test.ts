import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';

const here: string = dirname(fileURLToPath(import.meta.url));
const drawerCss = readFileSync(resolve(here, '../../../styles/drawer.css'), 'utf-8');
const mobileCss = readFileSync(resolve(here, '../../../styles/mobile.css'), 'utf-8');

describe('Thread title band, desktop and mobile alike', () => {
  it('desktop: page colour at rest, --header-bar-bottom in dark and --bg-secondary in light once scrolled', () => {
    expect(drawerCss).toMatch(/\n\.thread-view-header \{[^}]*background:\s*transparent/);
    expect(drawerCss).toMatch(/\.thread-view-header\.scrolled \{[^}]*background:\s*var\(--header-bar-bottom\)/);
    expect(drawerCss).toMatch(/\.thread-view-header\.scrolled \{[^}]*box-shadow:\s*inset 0 -1px 0 /);
    expect(drawerCss).toMatch(/html\[data-theme-mode="light"\] \.thread-view-header\.scrolled \{[^}]*background:\s*var\(--bg-secondary\)/);
    expect(drawerCss).toMatch(/html:not\(\[data-theme-mode="light"\]\) \.thread-view-header\.scrolled \.thread-title \{[^}]*color:\s*var\(--header-fg\)/);
  });

  it('mobile: page colour at rest, --header-bar-bottom in dark and --bg-secondary in light once scrolled', () => {
    expect(mobileCss).toMatch(/\.mobile-swipe-pane \.mobile-thread-title-row \{[^}]*background:\s*var\(--bg-primary\)/);
    expect(mobileCss).toMatch(/\.mobile-swipe-pane \.mobile-thread-title-row\.scrolled \{[^}]*background:\s*var\(--header-bar-bottom\)/);
    expect(mobileCss).toMatch(/\.mobile-swipe-pane \.mobile-thread-title-row\.scrolled \{[^}]*box-shadow:\s*inset 0 -1px 0 /);
    expect(mobileCss).toMatch(/html\[data-theme-mode="light"\] \.mobile-swipe-pane \.mobile-thread-title-row\.scrolled \{[^}]*background:\s*var\(--bg-secondary\)/);
    expect(mobileCss).toMatch(/html:not\(\[data-theme-mode="light"\]\) \.mobile-swipe-pane \.mobile-thread-title-row\.scrolled \.thread-title \{[^}]*color:\s*var\(--header-fg\)/);
  });

  it('draws no pseudo-element hairline under either row', () => {
    expect(drawerCss).not.toMatch(/\.thread-view-header::after/);
    expect(mobileCss).not.toMatch(/\.mobile-thread-title-row::before/);
  });
});
