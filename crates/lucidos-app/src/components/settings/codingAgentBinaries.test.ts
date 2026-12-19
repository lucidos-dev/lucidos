import { describe, it, expect } from 'vitest';
import { AGENT_CATALOG } from '@lucidos/agent-catalog';
import {
  MANAGED_BINARY_AGENTS,
  UNMANAGED_BINARY_AGENTS,
  binaryStatusLine,
  binaryVersionLabel,
  checkOutcome,
  storedOverride,
} from './CodingAgentBinariesSection';
import type { AgentBinaryStatus } from '../../api/types';
import type { CodingAgentUpdateStatus } from '../../api/client/settings';

const update = (partial: Partial<CodingAgentUpdateStatus>): CodingAgentUpdateStatus => ({
  agent: 'claude-code',
  state: 'installed',
  source: 'managed',
  path: '/opt/claude',
  installed_version: '2.4.0',
  latest_version: '2.4.0',
  archive_size_bytes: null,
  source_host: 'example.com',
  update_pending: false,
  skipped: false,
  rollback: false,
  provider_missing: false,
  last_error: null,
  check_error: null,
  ...partial,
});

describe('checkOutcome', () => {
  it('says all agents are up to date when nothing is pending', () => {
    expect(checkOutcome([update({}), update({ agent: 'codex' })]))
      .toEqual({ tone: 'ok', text: 'All up to date' });
  });

  it('names the one agent and version that has an update', () => {
    expect(checkOutcome([update({ update_pending: true, latest_version: '2.5.0' }), update({ agent: 'codex' })]))
      .toEqual({ tone: 'info', text: 'Claude Code v2.5.0 available' });
  });

  it('counts several pending updates', () => {
    expect(checkOutcome([
      update({ update_pending: true, latest_version: '2.5.0' }),
      update({ agent: 'codex', update_pending: true, latest_version: '1.0.0' }),
    ])).toEqual({ tone: 'info', text: '2 updates available' });
  });

  it('still names a skipped update, since its row offers it', () => {
    expect(checkOutcome([update({ update_pending: true, latest_version: '2.5.0', skipped: true })]))
      .toEqual({ tone: 'info', text: 'Claude Code v2.5.0 available' });
  });

  it('reports an install in progress rather than up to date', () => {
    expect(checkOutcome([update({ state: 'installing' })]))
      .toEqual({ tone: 'info', text: 'Installing Claude Code' });
    expect(checkOutcome([update({ state: 'installing' }), update({ agent: 'codex', state: 'installing' })]))
      .toEqual({ tone: 'info', text: 'Installing 2 agents' });
  });

  it('counts a note on an installed agent whose version is unknown', () => {
    expect(checkOutcome([update({ installed_version: null, check_error: 'x' })]))
      .toEqual({ tone: 'info', text: 'Check finished with a note for Claude Code' });
  });

  it('points at the row note when an installed agent could not be checked', () => {
    expect(checkOutcome([update({ check_error: 'Version 2.5.0 is not verified for this platform yet' })]))
      .toEqual({ tone: 'info', text: 'Check finished with a note for Claude Code' });
    expect(checkOutcome([update({ check_error: 'x' }), update({ agent: 'codex', check_error: 'y' })]))
      .toEqual({ tone: 'info', text: 'Check finished with notes for 2 agents' });
  });

  it('does not count a note on an agent that is not installed', () => {
    expect(checkOutcome([update({ state: 'not-installed', installed_version: null, check_error: 'x' })]))
      .toEqual({ tone: 'ok', text: 'All up to date' });
  });
});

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
