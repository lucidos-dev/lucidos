import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import { cssRules, REPO_ROOT, selectorList } from './css-rule-helpers';

const rules = cssRules(readFileSync(`${REPO_ROOT}/crates/lucidos-app/src/styles/chat/input-messages.css`, 'utf8'));

describe('compact chat controls keep their own box on touch', () => {
  it.each(['.icon-btn.follow-toggle', '.turn-controls .icon-btn'])('%s opts out of the shared tap-target floor', selector => {
    const rule = rules.find(r => r.atRules === '' && selectorList(r.selector).includes(selector));
    expect(rule?.props.get('min-width')).toBe('0');
    expect(rule?.props.get('min-height')).toBe('0');
  });
});
