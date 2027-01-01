import { describe, it, expect } from 'vitest';
import { exitCauseText, inputRefusalText, terminalStatusText } from './phase';

describe('the terminal status line', () => {
  it('stays hidden while checking, connecting, or attached', () => {
    expect(terminalStatusText({ kind: 'checking' })).toBe('');
    expect(terminalStatusText({ kind: 'live', state: { kind: 'connecting' } })).toBe('');
    expect(terminalStatusText({ kind: 'live', state: { kind: 'attached' } })).toBe('');
  });

  it('says when it is reconnecting', () => {
    expect(terminalStatusText({ kind: 'live', state: { kind: 'reconnecting', attempt: 1 } })).toBe('Reconnecting…');
  });

  it('says when the switch is off', () => {
    expect(terminalStatusText({ kind: 'off' })).toBe('Terminal is off.');
  });

  it('says what to do when the relay blocks the live connection', () => {
    expect(terminalStatusText({ kind: 'relay-blocked', gateway: 'peer' }))
      .toContain('Open this workspace on "peer" directly');
  });

  it('says what to do about input the terminal refused', () => {
    expect(inputRefusalText('busy')).toContain('press Ctrl-C to stop the running program');
    expect(inputRefusalText('too-large')).toBe('That paste is too large for the terminal. The limit is 1 MiB.');
  });

  it('gives a reason for every way a shell ends', () => {
    expect(exitCauseText('archived', null)).toBe('The thread was archived.');
    expect(exitCauseText('exited', 0)).toBe('The shell exited.');
    expect(exitCauseText('exited', 2)).toBe('The shell exited with status 2.');
  });
});
