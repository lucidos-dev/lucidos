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

  it('matches the follow toggle\'s circle size on desktop', () => {
    const base: string = readFileSync(resolve(here, '..', 'global', 'base.css'), 'utf-8');
    const size = cssRules(base).find(r => r.props.has('--scroll-chevron-size'))!;
    expect(rule('.reaction-row').props.get('--reaction-face')).toBe(size.props.get('--scroll-chevron-size'));
  });

  it('centres the last button on the follow toggle, whatever the two boxes measure', () => {
    const rows = rules.filter(r => r.selector === '.reaction-row');
    expect(rows.map(r => r.props.get('--reaction-button')).filter(Boolean))
      .toEqual(['var(--reaction-face)']);
    expect(rows[0].props.get('--reaction-inset'))
      .toBe('calc(var(--composer-control-inset) + (var(--scroll-chevron-size) - var(--reaction-button)) / 2)');
    expect(rows.map(r => r.props.get('margin-right')).filter(Boolean)).toEqual(['var(--reaction-inset)']);
    expect(rule('.reaction-row .icon-btn.inline-icon').props.get('width')).toBe('var(--reaction-button)');
  });

  it('paints a button\'s circle only while hovered or open', () => {
    expect(rule('.reaction-row .icon-btn.inline-icon::after').props.has('background')).toBe(false);
    expect(rule('.reaction-row .icon-btn.inline-icon:hover::after').props.has('background')).toBe(true);
    expect(rule('.reaction-row .icon-btn.inline-icon[aria-expanded="true"]::after').props.has('background')).toBe(true);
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

  it('caps user-bubble reaction-row upward tap reach at the row gap so it clears message content', () => {
    const bubbleRow = rule('.user-bubble > .reaction-row');
    expect(bubbleRow.props.get('--bubble-row-gap')).toBe('0.25rem');
    expect(bubbleRow.props.get('margin')).toBe('var(--bubble-row-gap) 0 0');

    const desktopSlop = rule('.user-bubble > .reaction-row .icon-btn.inline-icon::before');
    expect(desktopSlop.props.get('top')).toBe('calc(-1 * var(--bubble-row-gap))');
    expect(desktopSlop.props.get('transform')).toBe('translateX(-50%)');

    const phoneSlop = rule('.user-bubble > .reaction-row :is(.icon-btn.inline-icon, .reaction-chip)::before');
    expect(phoneSlop.props.get('top')).toBe('max(calc(-1 * var(--bubble-row-gap)), calc((100% - var(--icon-tap-target)) / 2))');
    expect(phoneSlop.props.get('bottom')).toBe('min(0rem, calc(100% - var(--icon-tap-target) + var(--bubble-row-gap)))');
    expect(phoneSlop.props.get('transform')).toBe('none');
  });
});
