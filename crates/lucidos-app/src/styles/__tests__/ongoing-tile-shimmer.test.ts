import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import { cssRules } from './css-rule-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const drawer = cssRules(readFileSync(resolve(here, '..', 'drawer.css'), 'utf-8'));

const rule = (selector: string) => drawer.find(r => r.selector === selector);

describe('selected ongoing tile shimmer stays visible across themes', () => {
  it('fits the label box to its text width so the shimmer does not sweep across empty space', () => {
    const label = rule('.ongoing-tile-label');
    expect(label?.props.get('align-self')).toBe('flex-start');
    expect(label?.props.get('max-width')).toBe('100%');
  });

  it('sweeps a bright --text-primary glint across a dimmed --text-primary base rather than --accent', () => {
    const shimmer = rule('.ongoing-tile-selected .ongoing-tile-label.running-shimmer');
    const bg = shimmer?.props.get('background-image') ?? '';
    expect(bg).toContain('color-mix(in srgb, var(--text-primary) 42%, transparent)');
    expect(bg).toContain('var(--text-primary) 50%');
    expect(bg).not.toContain('var(--accent)');
    expect(shimmer?.props.get('color')).toBe('var(--text-primary)');
  });

  it('restores solid --text-primary under reduced motion', () => {
    const reduced = rule(':root[data-motion="reduce"] .ongoing-tile-selected .ongoing-tile-label.running-shimmer');
    expect(reduced?.props.get('background')).toBe('none');
    expect(reduced?.props.get('color')).toBe('var(--text-primary)');
  });
});
