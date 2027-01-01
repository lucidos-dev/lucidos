import { describe, expect, it } from 'vitest';
import type { Exchange } from '../../store/thread-events';
import { lastResponseText } from './copyLastResponse';

function turn(...texts: string[]): Exchange {
  return {
    userEvent: { type: 'MessageReceived', text: 'Send a reply.' },
    userSeq: 1,
    steps: texts.map((text, i) => ({ seq: i + 2, event: { type: 'TextStreamed', text } })),
  };
}

describe('lastResponseText', () => {
  it('copies the newest turn that has a reply', () => {
    expect(lastResponseText([turn('first'), turn('sec', 'ond')], true)).toBe('second');
  });

  it('skips a newer turn with no reply yet', () => {
    expect(lastResponseText([turn('answer'), turn()], true)).toBe('answer');
  });

  it('is null when no turn has replied', () => {
    expect(lastResponseText([], true)).toBeNull();
    expect(lastResponseText([turn('   ')], true)).toBeNull();
  });

  it('separates texts around a step, and copies only the shown one with details off', () => {
    const split = turn('First.', 'Second.');
    split.steps.splice(1, 0,
      { seq: 10, event: { type: 'ToolCalled', name: 'search', args: {} } },
      { seq: 11, event: { type: 'ToolResult', name: 'search', result: 'ok' } });
    expect(lastResponseText([split], true)).toBe('First.\n\nSecond.');
    expect(lastResponseText([split], false)).toBe('Second.');
  });

  it('keeps the indentation of a code block that opens a text after a step', () => {
    const split = turn('Run this:\n', '\n    make lint\n    make test\n');
    split.steps.splice(1, 0,
      { seq: 10, event: { type: 'ToolCalled', name: 'search', args: {} } },
      { seq: 11, event: { type: 'ToolResult', name: 'search', result: 'ok' } });
    expect(lastResponseText([split], true)).toBe('Run this:\n\n    make lint\n    make test');
  });
});
