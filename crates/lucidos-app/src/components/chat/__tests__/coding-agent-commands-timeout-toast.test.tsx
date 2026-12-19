// @vitest-environment jsdom
import { beforeAll, describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import type { CodingAgentCommandsResponse } from '../../../api/client';

const okResponse: CodingAgentCommandsResponse = {
  control_commands: [{ subtype: 'set_model', label: 'Model', params: [] }],
  builtin_commands: ['clear'],
  skill_commands: [],
  has_active_session: true,
} as unknown as CodingAgentCommandsResponse;

const fetchCodingAgentCommands = vi.fn<() => Promise<CodingAgentCommandsResponse>>();

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  fetchCodingAgentCommands,
}));

const { ApiError } = await import('../../../api/client');
const { CodingAgentControlMenu } = await import('../CodingAgentControlMenu');
const { codingAgentCommandsReady } = await import('../controlMenuRequests');
const { controlMenuParts } = await import('../controlMenuParts');
const { useRungState, _resetRungCacheForTesting } = await import('../useRungState');
const {
  codingAgentSessionVersion, connectionStatus, engineRestarting, toasts,
} = await import('../../../store/store');

beforeAll(() => controlMenuParts.preload());

function RungHarness({ threadId }: { threadId?: string }) {
  useRungState({ threadId, codingAgent: 'claude-code' });
  return null;
}

let host: HTMLDivElement;

async function drainRetries(): Promise<void> {
  for (let i = 0; i < 12; i++) {
    await vi.advanceTimersByTimeAsync(1000);
  }
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(console, 'warn').mockImplementation(() => {});
  fetchCodingAgentCommands.mockReset();
  _resetRungCacheForTesting();
  codingAgentSessionVersion.value = 0;
  engineRestarting.value = false;
  connectionStatus.value = 'connected';
  toasts.value = [];
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('coding-agent commands & model list: a delivery failure is not a verdict', () => {
  it('stays silent on TimeoutError after exhausting retries for both menu and model list', async () => {
    fetchCodingAgentCommands.mockRejectedValue(
      new DOMException('Request timed out after 10000ms', 'TimeoutError'),
    );

    render(
      <>
        <CodingAgentControlMenu threadId="t-timeout" codingAgent="claude-code" />
        <RungHarness threadId="t-timeout" />
      </>,
      host,
    );
    await drainRetries();

    expect(toasts.value).toHaveLength(0);
  });

  it('stays silent on AbortError and transport TypeError', async () => {
    fetchCodingAgentCommands.mockRejectedValue(new DOMException('Fetch is aborted', 'AbortError'));

    render(
      <>
        <CodingAgentControlMenu threadId="t-abort" codingAgent="claude-code" />
        <RungHarness threadId="t-abort" />
      </>,
      host,
    );
    await drainRetries();
    expect(toasts.value).toHaveLength(0);

    fetchCodingAgentCommands.mockRejectedValue(new TypeError('Load failed'));
    codingAgentSessionVersion.value++;
    await drainRetries();

    expect(toasts.value).toHaveLength(0);
  });
});

describe('coding-agent commands & model list: a real verdict still surfaces and retracts on recovery', () => {
  it('raises one keyed toast per surface for ApiError while connected, and retracts both once a reload succeeds', async () => {
    fetchCodingAgentCommands.mockRejectedValue(new ApiError(500, 'Engine boom'));

    render(
      <>
        <CodingAgentControlMenu threadId="t-err" codingAgent="claude-code" />
        <RungHarness threadId="t-err" />
      </>,
      host,
    );
    await drainRetries();

    const messages = toasts.value.map(t => t.message);
    expect(messages).toContain('Failed to load coding-agent commands: 500 Engine boom');
    expect(messages).toContain('Failed to load the model list: 500 Engine boom');
    expect(toasts.value.every(t => typeof t.key === 'string' && t.key.length > 0)).toBe(true);

    fetchCodingAgentCommands.mockResolvedValue(okResponse);
    codingAgentSessionVersion.value++;
    await vi.advanceTimersByTimeAsync(100);

    expect(toasts.value).toHaveLength(0);
  });

  it('retracts both keyed error toasts when the controls unmount', async () => {
    fetchCodingAgentCommands.mockRejectedValue(new ApiError(500, 'Engine boom'));

    render(
      <>
        <CodingAgentControlMenu threadId="t-unmount" codingAgent="claude-code" />
        <RungHarness threadId="t-unmount" />
      </>,
      host,
    );
    await drainRetries();
    expect(toasts.value).toHaveLength(2);

    render(null, host);
    expect(toasts.value).toHaveLength(0);
  });
});

describe('coding-agent commands & model list: offline pauses retries and reconnect reloads', () => {
  it('invalidates an earlier in-flight request when switching context while disconnected', async () => {
    let resolveMenu!: (res: CodingAgentCommandsResponse) => void;
    let resolveRung!: (res: CodingAgentCommandsResponse) => void;
    const menuReq = new Promise<CodingAgentCommandsResponse>((resolve) => { resolveMenu = resolve; });
    const rungReq = new Promise<CodingAgentCommandsResponse>((resolve) => { resolveRung = resolve; });
    fetchCodingAgentCommands
      .mockReturnValueOnce(menuReq)
      .mockReturnValueOnce(rungReq);

    let sawStaleModel = false;
    function CapturingRungHarness({ threadId }: { threadId: string }) {
      const rung = useRungState({ threadId, codingAgent: 'claude-code' });
      sawStaleModel = rung.rungList.rows.some(r => r.value === 'stale-model' || r.label === 'Stale');
      return null;
    }

    render(
      <>
        <CodingAgentControlMenu threadId="t-a" codingAgent="claude-code" />
        <CapturingRungHarness threadId="t-a" />
      </>,
      host,
    );
    await vi.advanceTimersByTimeAsync(100);
    expect(fetchCodingAgentCommands).toHaveBeenCalledTimes(2);

    connectionStatus.value = 'disconnected';
    render(
      <>
        <CodingAgentControlMenu threadId="t-b" codingAgent="claude-code" />
        <CapturingRungHarness threadId="t-b" />
      </>,
      host,
    );
    await vi.advanceTimersByTimeAsync(100);
    expect(fetchCodingAgentCommands).toHaveBeenCalledTimes(2);

    const staleResponse: CodingAgentCommandsResponse = {
      control_commands: [{
        subtype: 'set_model',
        label: 'Model',
        params: [{ name: 'model', options: [{ value: 'stale-model', label: 'Stale' }] }],
      }],
      builtin_commands: ['stale-cmd'],
      skill_commands: ['stale-skill'],
      has_active_session: true,
    } as unknown as CodingAgentCommandsResponse;

    resolveMenu(staleResponse);
    resolveRung(staleResponse);
    await vi.advanceTimersByTimeAsync(100);

    expect(codingAgentCommandsReady.value).toBe(false);
    expect(sawStaleModel).toBe(false);
  });
  it('does not fetch while disconnected, and reloads once connection returns', async () => {
    connectionStatus.value = 'disconnected';
    fetchCodingAgentCommands.mockResolvedValue(okResponse);

    render(
      <>
        <CodingAgentControlMenu threadId="t-offline" codingAgent="claude-code" />
        <RungHarness threadId="t-offline" />
      </>,
      host,
    );
    await vi.advanceTimersByTimeAsync(5000);
    expect(fetchCodingAgentCommands).not.toHaveBeenCalled();

    connectionStatus.value = 'connected';
    await vi.advanceTimersByTimeAsync(100);
    expect(fetchCodingAgentCommands).toHaveBeenCalledTimes(2);
    expect(toasts.value).toHaveLength(0);
  });

  it('pauses retries mid-flight when connection drops and stays silent', async () => {
    fetchCodingAgentCommands.mockRejectedValue(new ApiError(500, 'dropped'));

    render(
      <>
        <CodingAgentControlMenu threadId="t-drop" codingAgent="claude-code" />
        <RungHarness threadId="t-drop" />
      </>,
      host,
    );
    await vi.advanceTimersByTimeAsync(100);
    const callsBeforeDrop = fetchCodingAgentCommands.mock.calls.length;
    expect(callsBeforeDrop).toBe(2);

    connectionStatus.value = 'disconnected';
    await drainRetries();
    expect(fetchCodingAgentCommands.mock.calls.length).toBeLessThanOrEqual(callsBeforeDrop + 2);
    expect(toasts.value).toHaveLength(0);
  });
});
