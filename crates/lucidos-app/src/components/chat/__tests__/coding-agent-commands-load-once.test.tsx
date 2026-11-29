// @vitest-environment jsdom
import { beforeAll, describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import type { CodingAgentCommandsResponse } from '../../../api/client';

const response: CodingAgentCommandsResponse = {
  control_commands: [{ subtype: 'set_model', label: 'Model', params: [] }],
  builtin_commands: ['clear'],
  skill_commands: [],
  has_active_session: true,
} as unknown as CodingAgentCommandsResponse;

const fetchCodingAgentCommands = vi.fn(() => Promise.resolve(response));

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  fetchCodingAgentCommands,
}));

const { CodingAgentControlMenu } = await import('../CodingAgentControlMenu');
const { controlMenuParts } = await import('../controlMenuParts');

beforeAll(() => controlMenuParts.preload());
const { codingAgentSessionVersion, engineRestarting } = await import('../../../store/store');
const { composeSelections } = await import('../../../store/composeSelections');

let host: HTMLDivElement;

function deferredCommands() {
  let resolve!: (value: CodingAgentCommandsResponse) => void;
  const promise = new Promise<CodingAgentCommandsResponse>(done => { resolve = done; });
  return { promise, resolve };
}

async function settle(): Promise<void> {
  for (let i = 0; i < 80; i++) await new Promise(r => setTimeout(r, 0));
}

beforeEach(() => {
  fetchCodingAgentCommands.mockClear();
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  codingAgentSessionVersion.value = 0;
  engineRestarting.value = false;
});

describe('the coding-agent commands read', () => {
  it('runs once in the compose view, and the button is ready', async () => {
    render(<CodingAgentControlMenu codingAgent="claude-code" />, host);
    await settle();

    expect(fetchCodingAgentCommands).toHaveBeenCalledTimes(1);
    expect(host.querySelector('.commands-btn-active')).not.toBeNull();
  });

  it('refetches once when a mounted thread gets a new session cue', async () => {
    render(<CodingAgentControlMenu threadId="t1" codingAgent="claude-code" />, host);
    await settle();
    expect(fetchCodingAgentCommands).toHaveBeenCalledTimes(1);

    codingAgentSessionVersion.value = 1;
    await settle();
    expect(fetchCodingAgentCommands).toHaveBeenCalledTimes(2);
  });

  it('restarts the compose command read once the engine becomes ready', async () => {
    engineRestarting.value = true;
    render(<CodingAgentControlMenu codingAgent="claude-code" />, host);
    await settle();
    expect(fetchCodingAgentCommands).not.toHaveBeenCalled();

    engineRestarting.value = false;
    await settle();
    expect(fetchCodingAgentCommands).toHaveBeenCalledTimes(1);
    expect(host.querySelector('.commands-btn-active')).not.toBeNull();
  });
});

describe('the compose commands follow the focused context', () => {
  afterEach(() => {
    composeSelections.value = new Map();
  });

  function lastRequest(): { repoId: unknown; codingAgent: unknown } {
    const calls = fetchCodingAgentCommands.mock.calls as unknown as unknown[][];
    const [, repoId, codingAgent] = calls[calls.length - 1];
    return { repoId, codingAgent };
  }

  it('refetches for the newly focused draft’s repo and backend', async () => {
    composeSelections.value = new Map([
      ['draft-a', { scope: { kind: 'external', repoId: 'repo-a' }, codingAgent: 'claude-code' }],
      ['draft-b', { scope: { kind: 'external', repoId: 'repo-b' }, codingAgent: 'codex' }],
    ]);
    render(<CodingAgentControlMenu composeThreadId="draft-a" />, host);
    await settle();
    expect(lastRequest()).toEqual({ repoId: 'repo-a', codingAgent: 'claude-code' });

    render(<CodingAgentControlMenu composeThreadId="draft-b" />, host);
    await settle();
    expect(lastRequest()).toEqual({ repoId: 'repo-b', codingAgent: 'codex' });
  });

  it('does not expose commands from a draft after switching to another repo', async () => {
    composeSelections.value = new Map([
      ['draft-a', { scope: { kind: 'external', repoId: 'repo-a' }, codingAgent: 'claude-code' }],
      ['draft-b', { scope: { kind: 'external', repoId: 'repo-b' }, codingAgent: 'claude-code' }],
    ]);
    const stale = deferredCommands();
    const current = deferredCommands();
    fetchCodingAgentCommands.mockReturnValueOnce(stale.promise).mockReturnValueOnce(current.promise);

    render(<CodingAgentControlMenu composeThreadId="draft-a" />, host);
    await settle();
    render(<CodingAgentControlMenu composeThreadId="draft-b" />, host);
    await settle();
    expect(lastRequest().repoId).toBe('repo-b');

    stale.resolve(response);
    await settle();
    expect(host.querySelector('.commands-btn-active')).toBeNull();

    current.resolve(response);
    await settle();
    expect(host.querySelector('.commands-btn-active')).not.toBeNull();
  });

  it('refetches for compose when an active thread hands over to a new thread', async () => {
    render(<CodingAgentControlMenu threadId="t1" codingAgent="claude-code" />, host);
    await settle();
    expect(lastRequest().repoId).toBeUndefined();

    render(<CodingAgentControlMenu codingAgent="claude-code" />, host);
    await settle();
    expect(lastRequest().repoId).toBe('');
  });
});
