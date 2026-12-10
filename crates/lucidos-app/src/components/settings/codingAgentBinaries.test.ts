import { describe, it, expect } from 'vitest';
import { AGENT_CATALOG } from '@lucidos/agent-catalog';
import {
  MANAGED_BINARY_AGENTS,
  UNMANAGED_BINARY_AGENTS,
  binaryStatusLine,
  binaryVersionLabel,
  storedOverride,
} from './CodingAgentBinariesSection';
import type { AgentBinaryStatus } from '../../api/types';

const status = (partial: Partial<AgentBinaryStatus>): AgentBinaryStatus => ({
  path: null,
  source: 'not-found',
  valid: false,
  ...partial,
});

describe('binaryStatusLine', () => {
  it('names the resolution source without repeating the path', () => {
    expect(
      binaryStatusLine(status({ source: 'override', valid: true, path: '/x/claude' }), 'claude'),
    ).toBe('Configured');
    expect(
      binaryStatusLine(status({ source: 'detected', valid: true, path: '/y/claude' }), 'claude'),
    ).toBe('Auto-detected');
    expect(
      binaryStatusLine(status({ source: 'path', valid: true, path: '/z/codex' }), 'codex'),
    ).toBe('Found on PATH');
    expect(binaryStatusLine(status({}), 'codex')).toContain('install codex');
  });

  it('surfaces the spawn error for an invalid override', () => {
    const line = binaryStatusLine(
      status({
        source: 'override',
        valid: false,
        path: '/typo/claude',
        error: "configured Claude Code binary '/typo/claude' does not exist, fix 'coding_agent_claude_path'",
      }),
      'claude',
    );
    expect(line).toContain('coding_agent_claude_path');
  });
});

describe('binaryVersionLabel', () => {
  it('renders the engine-reported version as a v-prefixed token', () => {
    expect(
      binaryVersionLabel(status({ source: 'detected', valid: true, version: '2.1.224' })),
    ).toBe('v2.1.224');
  });

  it('renders nothing when no version is known', () => {
    expect(binaryVersionLabel(status({ source: 'detected', valid: true }))).toBe('');
    expect(binaryVersionLabel(status({}))).toBe('');
  });
});

describe('storedOverride', () => {
  it('returns the override path only when one is stored', () => {
    expect(storedOverride(status({ source: 'override', path: '/x/claude' }))).toBe('/x/claude');
    expect(storedOverride(status({ source: 'detected', path: '/y/claude' }))).toBe('');
    expect(storedOverride(status({ source: 'not-found' }))).toBe('');
  });
});

describe('AGENT_CATALOG binary partitioning', () => {
  it('lists all four coding agents in the managed section', () => {
    expect(MANAGED_BINARY_AGENTS.map((agent) => agent.id)).toEqual(
      expect.arrayContaining(['claude-code', 'codex', 'pi', 'copilot']),
    );
  });

  it('partitions every catalog agent into managed or unmanaged by capability', () => {
    const combined = [...UNMANAGED_BINARY_AGENTS, ...MANAGED_BINARY_AGENTS];
    expect(combined.map((a) => a.id).sort()).toEqual(AGENT_CATALOG.map((a) => a.id).sort());
    for (const agent of UNMANAGED_BINARY_AGENTS) {
      expect(agent.capabilities.supports_managed_install).toBe(false);
    }
    for (const agent of MANAGED_BINARY_AGENTS) {
      expect(agent.capabilities.supports_managed_install).toBe(true);
    }
  });
});
