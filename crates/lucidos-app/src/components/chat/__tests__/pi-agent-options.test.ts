import { expect, it } from 'vitest';
import { composeCodingAgentOptions } from '../ComposeDestinationRow';

it('lists Pi only when the engine reports it installed and servable', () => {
  expect(composeCodingAgentOptions(false).map(row => row.value)).toEqual(['claude-code', 'codex']);
  expect(composeCodingAgentOptions(true).map(row => row.value)).toEqual(['claude-code', 'codex', 'pi']);
  expect(composeCodingAgentOptions(true)[2]?.label).toBe('Pi');
});
