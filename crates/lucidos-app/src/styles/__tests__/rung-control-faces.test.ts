import { describe, it, expect } from 'vitest';
// @ts-expect-error — Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error — same
import { dirname, resolve } from 'node:path';
// @ts-expect-error — same
import { fileURLToPath } from 'node:url';

const here: string = dirname(fileURLToPath(import.meta.url));
const css: string = readFileSync(resolve(here, '../chat/rung-control.css'), 'utf-8').replace(/\/\*[\s\S]*?\*\//g, '');
const PHONE_BLOCK = /@media \(--phone-layout\) \{[\s\S]*?\n\}/g;
const COMPACT_RULE = /(?:^|\n)((?:\[data-composer-compact\][^{}]*?)) \{([^}]*)\}/g;
const phone = [...css.matchAll(PHONE_BLOCK)].map((m) => m[0]).join('\n');
const compact = [...css.matchAll(COMPACT_RULE)]
  .map((m) => `${m[1].split('[data-composer-compact] ').join('')} {${m[2]}}`).join('\n');
const desktop = css.replace(PHONE_BLOCK, '').replace(COMPACT_RULE, '');

function rule(source: string, selector: string): string {
  return source.match(new RegExp(`(?:^|\\n)\\s*${selector.replace(/[.[\]"()>:]/g, '\\$&')} \\{([^}]*)\\}`))?.[1] ?? '';
}

describe('the rung control keeps one face per face set', () => {
  it('keeps no width breakpoint and no shedding level', () => {
    expect(css).not.toContain('@container');
    expect(css).not.toContain('data-shed');
  });

  it('adapts the desktop label width to the widest ladder model name up to a cap, and fixes the compact width', () => {
    expect(rule(desktop, '.rung-label-slot')).toContain('max-width: var(--rung-label-width);');
    expect(rule(desktop, '.rung-sizer')).toContain('grid-area: 1 / 1;');
    expect(rule(desktop, '.rung-sizer')).toContain('height: 0;');
    expect(rule(desktop, '.rung-control')).toMatch(/--rung-label-width: [\d.]+rem;/);
    expect(rule(compact, '.rung-label-slot')).toContain('width: var(--rung-label-width);');
    expect(rule(compact, '.rung-control')).toMatch(/--rung-label-width: [\d.]+rem;/);
  });

  it('centers the stacked model and indented effort pair together and ends a long name in an ellipsis', () => {
    expect(rule(css, '.rung-control')).toContain('min-height: var(--rung-height);');
    expect(rule(desktop, '.rung-label-slot')).toContain('justify-items: center;');
    expect(rule(css, '.rung-label')).toContain('overflow: hidden;');
    expect(rule(css, '.rung-pair')).toContain('flex-direction: column;');
    expect(rule(css, '.rung-pair')).toContain('align-items: flex-start;');
    expect(rule(css, '.rung-name')).toContain('text-overflow: ellipsis;');
    expect(rule(css, '.rung-effort')).toContain('flex-shrink: 0;');
    expect(rule(css, '.rung-effort')).toContain('font-size: var(--font-size-3xs);');
    expect(rule(css, '.rung-effort')).toContain('padding-left: 0.375rem;');
  });

  it('hides the badge on the desktop face', () => {
    expect(rule(desktop, '.rung-intelligence')).toContain('display: none;');
  });

  it('shows the badge alone on the compact face, as plain text in a bare frame', () => {
    expect(rule(compact, '.rung-intelligence')).toContain('display: inline;');
    const badge = rule(css, '.rung-intelligence');
    expect(badge).not.toContain('background');
    expect(badge).not.toContain('padding');
    const hidden = compact.match(/([^{}]+) \{\s*display: none;\s*\}/)![1].split(',').map((s) => s.trim());
    expect(hidden).toEqual([
      '.rung-sizer',
      '.rung-effort',
      '.rung-label:has(> .rung-intelligence) .rung-name',
      '.rung-pill .rung-step',
      '.rung-trigger > svg',
    ]);
    expect(rule(compact, '.rung-pill .rung-trigger')).toContain('border-inline: 0;');
  });

  it('overhangs the send button equally above and below, so the row stays one height', () => {
    expect(css).toContain('margin-block: calc((var(--send-round-size) - var(--rung-height)) / 2);');
  });

  it('is as tall as the round Send on a phone, and only there', () => {
    expect(rule(phone, '.rung-control')).toContain('--rung-height: 2.25rem;');
    expect(compact).not.toContain('--rung-height');
  });

  it('reads the face set from the row, in no media query', () => {
    expect(phone).not.toContain('.rung-label');
    expect(phone).not.toContain('.rung-intelligence');
  });

  it('takes the skeleton out of flow while it waits out its minimum, so it never sizes the picker', () => {
    const held = rule(css, '.rung-label-fade.loading-fade-held > .loading-fade-skeleton');
    expect(held).toContain('position: absolute;');
    expect(held).toContain('inset: 0;');
  });

  it('draws one capsule, with a divider each side of the trigger', () => {
    expect(rule(css, '.rung-pill')).toContain('border: 1px solid var(--border-color);');
    expect(rule(css, '.rung-pill button')).toContain('border: 0;');
    expect(rule(desktop, '.rung-pill .rung-trigger')).toContain('border-inline: 1px solid var(--border-color);');
  });
});
