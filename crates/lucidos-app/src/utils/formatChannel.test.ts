import { describe, it, expect } from 'vitest';
import { formatChannel, formatThreadChannelLabel } from './formatChannel';

describe('formatChannel', () => {
  it('formats known channels', () => {
    expect(formatChannel('chat')).toBe('Lucidos');
    expect(formatChannel('claude_code')).toBe('Coding agent');
    expect(formatChannel('trigger')).toBe('Trigger');
  });

  it('returns ERROR for error_unknown_channel', () => {
    expect(formatChannel('error_unknown_channel')).toBe('ERROR');
  });

  it('returns raw value for unrecognized channels', () => {
    expect(formatChannel('something_else')).toBe('something_else');
  });
});

describe('formatThreadChannelLabel', () => {
  it('reads "Codex" for a Codex-backed coding-agent thread', () => {
    expect(formatThreadChannelLabel('claude_code', 'codex')).toBe('Codex');
  });

  it('reads "Claude Code" for a Claude Code coding-agent thread', () => {
    expect(formatThreadChannelLabel('claude_code', 'claude-code')).toBe('Claude Code');
  });

  it('uses the coding-agent label when backend identity is absent', () => {
    expect(formatThreadChannelLabel('claude_code')).toBe('Coding agent');
    expect(formatThreadChannelLabel('claude_code', null)).toBe('Coding agent');
  });

  it('reads "Lucidos Agent" for plain chat / Lucidos threads', () => {
    expect(formatThreadChannelLabel('chat')).toBe('Lucidos Agent');
    expect(formatThreadChannelLabel('lucidos')).toBe('Lucidos Agent');
  });

  it('ignores codingAgent for non-coding channels', () => {
    expect(formatThreadChannelLabel('chat', 'codex')).toBe('Lucidos Agent');
    expect(formatThreadChannelLabel('trigger', 'codex')).toBe('Trigger');
  });
});
