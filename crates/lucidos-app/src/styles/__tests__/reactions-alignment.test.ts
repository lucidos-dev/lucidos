import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';

import { cssRules } from './css-rule-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const reactionsCss: string = readFileSync(resolve(here, '..', 'chat', 'reactions.css'), 'utf-8');
const rules = cssRules(reactionsCss);

function rule(selector: string) {
  const match = rules.find(r => r.selector === selector);
  expect(match, `missing rule for ${selector}`).toBeDefined();
  return match!;
}

describe('reaction button and emoji picker alignment', () => {
  it('draws the smiley, edit and delete as one round face, sized like the pills', () => {
    const face = rule('.reaction-row .icon-btn.inline-icon::after');
    expect(face.props.get('inset')).toBe('calc((100% - var(--reaction-face)) / 2)');
    expect(face.props.get('border-radius')).toBe('var(--radius-round)');
    expect(rule('.reaction-row .reaction-chip').props.get('height')).toBe('var(--reaction-face)');
    expect(rules.some(r => /\.reaction-add/.test(r.selector))).toBe(false);
  });

  it('fits .emoji-grid columns to the width at any UI scale, and packs short results left', () => {
    expect(rule('.emoji-grid').props.get('grid-template-columns')).toBe('repeat(auto-fill, minmax(2.375rem, 1fr))');
  });

  it('gives up the footer before the results when the picker is short', () => {
    const picker = rule('.emoji-picker.surface');
    expect(picker.props.get('max-height')).toBe('var(--picker-height)');
    expect(rule('.emoji-foot').props.get('height')).toMatch(/^clamp\(0px, .*var\(--picker-height\).*\)$/);
  });

  it('takes the footer out of the tab order once it has no height', () => {
    expect(rule('.emoji-foot').props.get('container')).toBe('emoji-foot / size');
    expect(reactionsCss).toMatch(/@container emoji-foot \(max-height: 0px\) \{\s*\.emoji-foot \.icon-btn \{\s*display: none;/);
  });

  it('centers each emoji inside its .emoji-grid cell', () => {
    const cell = rule('.emoji-grid .icon-btn');
    expect(cell.props.get('justify-content')).toBe('center');
    expect(cell.props.get('padding')).toBe('0');
    expect(cell.props.get('content-visibility')).not.toBe('auto');
  });
});
