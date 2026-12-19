import { expect, it } from 'vitest';
import postcss from 'postcss';
import { readStyleSheet } from './css-rule-helpers';

it('keeps a hidden Mermaid frame measurable without showing it', () => {
  const sheet = postcss.parse(readStyleSheet('chat/mermaid.css'));
  const hidden = sheet.nodes.find(node => node.type === 'rule'
    && node.selector === '.mermaid-block .mermaid-frame[hidden]');
  if (hidden?.type !== 'rule') throw new Error('missing hidden Mermaid frame rule');

  const props = new Map(hidden.nodes.flatMap(node => node.type === 'decl' ? [[node.prop, node] as const] : []));
  expect(props.get('display')).toMatchObject({ value: 'block', important: true });
  expect(props.get('position')?.value).toBe('absolute');
  expect(props.get('visibility')?.value).toBe('hidden');
  expect(props.get('pointer-events')?.value).toBe('none');
});

it.each([
  ['.inline-step .step-icon svg', '0.7em', '1cap'],
  ['.inline-step .step-fold .disclosure-chevron svg', '1.05em', '1.5cap'],
])('keeps an em size before the cap size on %s', (selector, fallback, size) => {
  const sheet = postcss.parse(readStyleSheet('steps.css'));
  for (const axis of ['height', 'width']) {
    const values: string[] = [];
    sheet.walkRules(selector, rule => {
      rule.walkDecls(axis, decl => { values.push(decl.value); });
    });
    expect(values).toEqual([fallback, size]);
  }
});
