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
    expect(lastResponseText([turn('first'), turn('sec', 'ond')])).toBe('second');
  });

  it('skips a newer turn with no reply yet', () => {
    expect(lastResponseText([turn('answer'), turn()])).toBe('answer');
  });

  it('is null when no turn has replied', () => {
    expect(lastResponseText([])).toBeNull();
    expect(lastResponseText([turn('   ')])).toBeNull();
  });
});
