import { describe, expect, it } from 'vitest';
import { commandsTriggerLit } from './controlMenuRequests';

describe('commandsTriggerLit', () => {
  it('lights when commands are ready', () => {
    expect(commandsTriggerLit(true, 'loaded', false)).toBe(true);
  });

  it('holds lit while a switch refetches commands, so the icon does not blink', () => {
    expect(commandsTriggerLit(false, 'not-loaded', true)).toBe(true);
    expect(commandsTriggerLit(false, 'loading', true)).toBe(true);
  });

  it('stays dim while the first load is in flight', () => {
    expect(commandsTriggerLit(false, 'loading', false)).toBe(false);
  });

  it('dims once a load settles with no commands or fails', () => {
    expect(commandsTriggerLit(false, 'loaded', true)).toBe(false);
    expect(commandsTriggerLit(false, 'failed', true)).toBe(false);
  });
});
