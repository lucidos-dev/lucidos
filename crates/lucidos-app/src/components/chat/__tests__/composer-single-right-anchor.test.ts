import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';

const here: string = dirname(fileURLToPath(import.meta.url));
const promptSource = readFileSync(resolve(here, '../PromptInput.tsx'), 'utf-8');

function at(needle: string, from = 0): number {
  const i = promptSource.indexOf(needle, from);
  if (i < 0) throw new Error(`${needle} not found in PromptInput.tsx`);
  return i;
}

function textRowSpan(): string {
  const open = at('<div class="prompt-row">');
  return promptSource.slice(open, at('<div class={rowClass}', open));
}

describe('the composer has one control on its right edge', () => {
  it('renders no button in the text row', () => {
    expect(textRowSpan()).not.toMatch(/<button\b/);
  });

  it('renders at most one OverflowMenu in .prompt-actions-row', () => {
    const rowSpan = promptSource.slice(at('<div class={rowClass}'));
    const menus = rowSpan.match(/<OverflowMenu\b/g) ?? [];
    expect(menus).toHaveLength(1);
    expect(at('<OverflowMenu')).toBeGreaterThan(at('<div class={rowClass}'));
  });

  it('places the fold cluster ahead of the right-hand action group', () => {
    expect(at('<OverflowMenu')).toBeLessThan(at('<PromptActionsRight '));
  });

  it('folds from the fold order and renders the row order', () => {
    expect(promptSource).toContain('const foldActions = members.foldOrder;');
    expect(at('<OverflowMenu')).toBeLessThan(at('{members.row.map(renderMember)}'));
    expect(at('{members.row.map(renderMember)}')).toBeLessThan(at('<PromptActionsRight '));
  });

  it('measures foldable members with foldAttrs and MORE_TRIGGER_ATTRS', () => {
    expect(promptSource).toMatch(
      /const foldAttrs = \(key: string\) => \(\{ 'data-row-item': 'fold', \[FOLD_KEY_ATTR\]: key \}\);/,
    );
    expect(promptSource).toMatch(/triggerAttrs=\{MORE_TRIGGER_ATTRS\}/);
  });
});
