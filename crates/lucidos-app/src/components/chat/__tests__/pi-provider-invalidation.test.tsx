// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { startIdlePrefetch } from '../../../utils/idlePrefetch';
import type { CodingAgentCommandsResponse } from '../../../api/client';

function makePiResponse(efforts: string[]): CodingAgentCommandsResponse {
  return {
    control_commands: [
      {
        subtype: 'set_model',
        label: 'Model',
        params: [
          {
            name: 'model',
            options: [
              {
                value: 'gemini-4-neon',
                label: 'Gemini 4 Neon',
                description: '',
                reasoning_efforts: efforts,
                default_effort: 'medium',
              },
            ],
          },
        ],
      },
      {
        subtype: 'set_reasoning_effort',
        label: 'Effort',
        params: [
          {
            name: 'effort',
            options: efforts.map(e => ({ value: e, label: e, description: '' })),
          },
        ],
      },
    ],
    builtin_commands: [],
    skill_commands: [],
    has_active_session: false,
    current_model: 'gemini-4-neon',
    current_reasoning_effort: 'medium',
    ladder_rungs: efforts.map(e => ({
      model: 'gemini-4-neon',
      effort: e,
      intelligence: 1,
      cost: 1,
    })),
  } as unknown as CodingAgentCommandsResponse;
}

const fetchCodingAgentCommands = vi.fn<(...args: unknown[]) => Promise<CodingAgentCommandsResponse>>();

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  fetchCodingAgentCommands,
}));

const { useRungState, _resetRungCacheForTesting } = await import('../useRungState');
const { configuredProviders } = await import('../../../store/store');

let host: HTMLDivElement;

function deferred() {
  let resolve!: (value: CodingAgentCommandsResponse) => void;
  const promise = new Promise<CodingAgentCommandsResponse>(done => { resolve = done; });
  return { promise, resolve };
}

async function settle(): Promise<void> {
  for (let i = 0; i < 40; i++) await new Promise(r => setTimeout(r, 0));
}

function Probe({ agent, onRows }: { agent: 'claude-code' | 'pi'; onRows: (values: string[]) => void }) {
  const state = useRungState({ codingAgent: agent });
  onRows(state.rungList.rows.map(r => r.value));
  return null;
}

beforeEach(() => {
  _resetRungCacheForTesting();
  fetchCodingAgentCommands.mockReset();
  configuredProviders.value = ['vertex'];
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  configuredProviders.value = null;
  _resetRungCacheForTesting();
});

describe('Pi picker invalidation on configuredProviders change', () => {
  it('reloads mounted Pi picker and ignores a stale in-flight prefetch resolving last', async () => {
    const stalePiPrefetch = deferred();
    let lastRows: string[] = [];

    fetchCodingAgentCommands.mockImplementation((_threadId, _repoId, agent) => {
      if (agent === 'pi' && configuredProviders.peek()?.includes('vertex')) {
        return stalePiPrefetch.promise;
      }
      if (agent === 'pi') {
        return Promise.resolve(makePiResponse(['low', 'medium', 'high']));
      }
      return Promise.resolve(makePiResponse(['low', 'medium', 'high', 'xhigh']));
    });

    const warmPiPrefetchUnderVertexFromClaudeCode = async () => {
      render(<Probe agent="claude-code" onRows={() => {}} />, host);
      await vi.waitFor(() => expect(fetchCodingAgentCommands).toHaveBeenCalled());
      expect(fetchCodingAgentCommands.mock.calls.map(([, , agent]) => agent)).toEqual(['claude-code']);
      startIdlePrefetch();
      await vi.waitFor(() => expect(fetchCodingAgentCommands.mock.calls.some(([, , agent]) => agent === 'pi')).toBe(true));
    };
    const switchToOpenRouterOnlyWhilePrefetchInFlight = async () => {
      configuredProviders.value = ['openrouter'];
      await settle();
    };
    const openPiPicker = async () => {
      render(<Probe agent="pi" onRows={(rows) => { lastRows = rows; }} />, host);
      await settle();
    };
    const resolveStaleVertexPrefetchWithXhighLast = async () => {
      stalePiPrefetch.resolve(makePiResponse(['low', 'medium', 'high', 'xhigh']));
      await settle();
    };

    await warmPiPrefetchUnderVertexFromClaudeCode();
    await switchToOpenRouterOnlyWhilePrefetchInFlight();
    await openPiPicker();
    expect(lastRows.some(v => v.includes('xhigh'))).toBe(false);
    expect(lastRows.some(v => v.includes('high'))).toBe(true);

    await resolveStaleVertexPrefetchWithXhighLast();
    expect(lastRows.some(v => v.includes('xhigh'))).toBe(false);
  });

  it('reloads when configuredProviders changes while Pi picker is already mounted', async () => {
    let lastRows: string[] = [];
    fetchCodingAgentCommands.mockImplementation(() => {
      const hasVertex = configuredProviders.peek()?.includes('vertex');
      return Promise.resolve(makePiResponse(hasVertex ? ['low', 'medium', 'high', 'xhigh'] : ['low', 'medium', 'high']));
    });

    render(<Probe agent="pi" onRows={(rows) => { lastRows = rows; }} />, host);
    await settle();
    expect(lastRows.some(v => v.includes('xhigh'))).toBe(true);

    configuredProviders.value = ['openrouter'];
    await settle();
    expect(lastRows.some(v => v.includes('xhigh'))).toBe(false);
    expect(lastRows.some(v => v.includes('high'))).toBe(true);
  });

  it('offers no rows from the previous providers while the reload is pending or failing', async () => {
    let lastRows: string[] = [];
    const pendingOpenRouterReload = deferred();
    let openRouterFails = false;
    fetchCodingAgentCommands.mockImplementation(() => {
      if (configuredProviders.peek()?.includes('vertex')) {
        return Promise.resolve(makePiResponse(['low', 'medium', 'high', 'xhigh']));
      }
      return openRouterFails ? Promise.reject(new Error('offline')) : pendingOpenRouterReload.promise;
    });

    render(<Probe agent="pi" onRows={(rows) => { lastRows = rows; }} />, host);
    await settle();
    expect(lastRows.some(v => v.includes('xhigh'))).toBe(true);

    configuredProviders.value = ['openrouter'];
    await settle();
    expect(lastRows.some(v => v.includes('xhigh'))).toBe(false);

    openRouterFails = true;
    configuredProviders.value = ['vertex'];
    await settle();
    expect(lastRows.some(v => v.includes('xhigh'))).toBe(true);
    configuredProviders.value = ['openrouter'];
    await settle();
    expect(lastRows.some(v => v.includes('xhigh'))).toBe(false);
  });
});
