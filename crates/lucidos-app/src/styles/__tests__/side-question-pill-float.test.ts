import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';

import { cssRules } from './css-rule-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const inputCss = readFileSync(resolve(here, '../chat/input-messages.css'), 'utf-8');
const mobileCss = readFileSync(resolve(here, '../mobile.css'), 'utf-8');
const promptSource = readFileSync(resolve(here, '../../components/chat/PromptInput.tsx'), 'utf-8');

const LIFT = ':has([data-overlay-panel]):not(:has(.modal-overlay))';

function rule(selector: string, css = inputCss, atRules = ''): Map<string, string> {
  const found = cssRules(css).filter(r => r.selector === selector && r.atRules === atRules);
  expect(found.length, `expected exactly one \`${selector}\` rule`).toBe(1);
  return found[0].props;
}

describe('the Side question mode pill floats without shifting the bottom controls', () => {
  it('wraps the Disclosure in a floating slot inside the prompt container', () => {
    expect(promptSource).toMatch(
      /<div key="side-question-mode-slot" class="side-question-mode-slot">\s*<Disclosure key="side-question-mode" open=\{sideQuestionMode\}>/,
    );
    expect(promptSource).toContain(
      '<span class="side-question-mode-icon" aria-hidden="true"><SideQuestionIcon /></span>',
    );
  });

  it('aligns the slot and pill with the follow toggle above the prompt box', () => {
    const slot = rule('.side-question-mode-slot');
    const follow = rule('.follow-toggle');
    expect(slot.get('position')).toBe('absolute');
    expect(slot.get('bottom')).toBe(follow.get('bottom'));
    expect(slot.get('left')).toBe('calc(var(--turn-body-inset) + var(--composer-control-inset))');
    expect(slot.get('z-index')).toBe('calc(var(--z-float) + 1)');
    expect(slot.get('pointer-events')).toBe('none');
    expect(slot.get('transition')).toContain('translate var(--bars-glide-duration, 0s) ease');
    expect(slot.get('transition')).toContain('opacity var(--bars-glide-duration, 0s) ease');

    const pill = rule('.side-question-mode-pill');
    const floating = rule('.scroll-to-top, .scroll-to-bottom, .follow-toggle');
    expect(pill.get('height')).toBe(floating.get('height'));
    expect(pill.get('border-radius')).toBe(floating.get('border-radius'));
    expect(pill.get('background')).toBe(floating.get('background'));
    expect(pill.get('backdrop-filter')).toBe(floating.get('backdrop-filter'));
    expect(pill.get('border')).toBe(floating.get('border'));
    expect(pill.get('opacity')).toBe(
      rule('.scroll-to-top.visible, .scroll-to-bottom.visible, .follow-toggle').get('opacity'),
    );
    expect(pill.get('font-weight')).toBe('500');
    expect(pill.get('color')).toBe('var(--text-primary)');
    const icon = rule('.side-question-mode-icon');
    expect(icon.get('width')).toBe('var(--icon-size-md)');
    expect(icon.get('height')).toBe('var(--icon-size-md)');
    expect(icon.get('color')).toBe('var(--accent)');
    expect(rule('.side-question-mode-leave').get('color')).toBe('var(--text-secondary)');
  });

  it('hides with the prompt box when mobile dynamic bars slide the prompt away', () => {
    const followLiftRule = cssRules(mobileCss).find(
      r => r.selector.includes('.follow-toggle') && r.selector.includes('.side-question-mode-slot'),
    );
    expect(followLiftRule, '.side-question-mode-slot must not stay lifted with .follow-toggle').toBeUndefined();

    const awaySlotRule = cssRules(mobileCss).find(
      r => r.selector.includes('.prompt-area[data-prompt-away] .side-question-mode-slot'),
    );
    expect(awaySlotRule, 'expected mobile dynamic-bars hide rule for .side-question-mode-slot').toBeDefined();
    expect(awaySlotRule!.props.get('translate')).toBe('0 calc(100% + var(--scroll-chevron-inset))');
    expect(awaySlotRule!.props.get('opacity')).toBe('0');

    const awayPillRule = cssRules(mobileCss).find(
      r => r.selector.includes('.prompt-area[data-prompt-away] .side-question-mode-pill'),
    );
    expect(awayPillRule, 'expected pointer-events: none on hidden .side-question-mode-pill').toBeDefined();
    expect(awayPillRule!.props.get('pointer-events')).toBe('none');
  });

  it('keeps the pill clickable while letting clicks pass through its slot and staying inert behind overlays', () => {
    expect(rule('.side-question-mode-pill').has('pointer-events')).toBe(false);
    expect(rule(':root:not([data-overlay-open]) .side-question-mode-pill').get('pointer-events')).toBe('auto');
  });

  it('drops beneath an open composer menu like the follow toggle', () => {
    expect(rule(`.prompt-area${LIFT} .side-question-mode-slot`).get('z-index')).toBe('auto');
  });
});
