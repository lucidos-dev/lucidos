import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { cancelChat, checkHealth, fetchCodingAgentCommands, submitChat } from './client';
import { codingAgentSessionVersion } from '../store/store';


const originalFetch = globalThis.fetch;

describe('mutating fetch retry on TypeError', () => {
  let mockFetch: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    mockFetch = vi.fn();
    globalThis.fetch = mockFetch as unknown as typeof fetch;
  });

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('cancelChat does not retry a lost take-back response', async () => {
    mockFetch.mockRejectedValueOnce(new TypeError('Load failed'));
    await expect(cancelChat('thread-123')).rejects.toThrow('Load failed');
    expect(mockFetch).toHaveBeenCalledTimes(1);
  });

  it('cancelChat does NOT retry on a non-network error (HTTP 500)', async () => {
    mockFetch.mockResolvedValueOnce(new Response('boom', { status: 500 }));

    await expect(cancelChat('thread-123')).rejects.toThrow();
    expect(mockFetch).toHaveBeenCalledTimes(1);
  });

  it('cancelChat does NOT retry on a non-transport TypeError (real programming bug)', async () => {
    mockFetch.mockRejectedValueOnce(new TypeError("Cannot read property 'foo' of undefined"));

    await expect(cancelChat('thread-123')).rejects.toThrow();
    expect(mockFetch).toHaveBeenCalledTimes(1);
  });

  it('submitChat does NOT retry on TypeError (not idempotent — would duplicate the message)', async () => {
    mockFetch.mockRejectedValueOnce(new TypeError('Load failed'));

    await expect(
      submitChat({ message: 'hi', mode: 'human', event_id: 'evt-1', thread_id: 't-1' }),
    ).rejects.toThrow('Load failed');
    expect(mockFetch).toHaveBeenCalledTimes(1);
  });

  it('submitChat carries a deadline, so a stalled POST cannot hang for minutes', async () => {
    mockFetch.mockResolvedValueOnce(new Response('{"event_id":"evt-1"}', { status: 200 }));

    await submitChat({ message: 'hi', mode: 'human', event_id: 'evt-1', thread_id: 't-1' });

    expect(mockFetch.mock.calls[0][1].signal).toBeInstanceOf(AbortSignal);
  });
});

describe('fetchCodingAgentCommands url construction', () => {
  let mockFetch: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    mockFetch = vi.fn().mockResolvedValue(new Response(JSON.stringify({
      control_commands: [],
      builtin_commands: [],
      skill_commands: [],
      current_model: null,
      current_reasoning_effort: null,
      has_active_session: false,
    }), { status: 200 }));
    globalThis.fetch = mockFetch as unknown as typeof fetch;
  });

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('passes repo_id="" explicitly when repoId is empty string (default Lucidos)', async () => {
    await fetchCodingAgentCommands(undefined, '');
    const [url] = mockFetch.mock.calls[0];
    expect(url).toBe('/api/v1/claude-code/commands?repo_id=');
  });

  it('passes repo_id when a specific repoId is given', async () => {
    await fetchCodingAgentCommands(undefined, 'repo-uuid-123');
    const [url] = mockFetch.mock.calls[0];
    expect(url).toBe('/api/v1/claude-code/commands?repo_id=repo-uuid-123');
  });

  it('omits repo_id when repoId is undefined (no compose context)', async () => {
    await fetchCodingAgentCommands('thread-abc');
    const [url] = mockFetch.mock.calls[0];
    expect(url).toBe('/api/v1/claude-code/commands?thread_id=thread-abc');
  });

  it('passes both thread_id and repo_id when both are given', async () => {
    await fetchCodingAgentCommands('thread-abc', 'repo-uuid-123');
    const [url] = mockFetch.mock.calls[0];
    expect(url).toBe('/api/v1/claude-code/commands?thread_id=thread-abc&repo_id=repo-uuid-123');
  });

  it('omits the query string entirely when neither argument is given', async () => {
    await fetchCodingAgentCommands();
    const [url] = mockFetch.mock.calls[0];
    expect(url).toBe('/api/v1/claude-code/commands');
  });

  it('passes coding_agent for compose-view codex selection', async () => {
    await fetchCodingAgentCommands(undefined, '', 'codex');
    const [url] = mockFetch.mock.calls[0];
    expect(url).toBe('/api/v1/claude-code/commands?repo_id=&coding_agent=codex');
  });

  it('omits coding_agent for the claude-code default', async () => {
    await fetchCodingAgentCommands(undefined, '', 'claude-code');
    const [url] = mockFetch.mock.calls[0];
    expect(url).toBe('/api/v1/claude-code/commands?repo_id=');
  });

  it('ignores coding_agent when a thread_id is given — backend resolves from the thread', async () => {
    await fetchCodingAgentCommands('thread-abc', undefined, 'codex');
    const [url] = mockFetch.mock.calls[0];
    expect(url).toBe('/api/v1/claude-code/commands?thread_id=thread-abc');
  });

  it('shares a request only for identical in-flight command reads', async () => {
    mockFetch.mockImplementation(() => Promise.resolve(Response.json({ control_commands: [] })));
    const first = fetchCodingAgentCommands(undefined, '');
    const same = fetchCodingAgentCommands(undefined, '', 'claude-code');
    const otherAgent = fetchCodingAgentCommands(undefined, '', 'pi');
    const otherRepo = fetchCodingAgentCommands(undefined, 'repo-uuid-123');
    await Promise.all([first, same, otherAgent, otherRepo]);
    expect(mockFetch).toHaveBeenCalledTimes(3);

    await fetchCodingAgentCommands(undefined, '');
    expect(mockFetch).toHaveBeenCalledTimes(4);
  });

  it('starts a fresh read after invalidation and does not let the old read clear it', async () => {
    let releaseStale!: (response: Response) => void;
    let releaseLatest!: (response: Response) => void;
    mockFetch.mockReturnValueOnce(new Promise<Response>(resolve => { releaseStale = resolve; }))
      .mockReturnValueOnce(new Promise<Response>(resolve => { releaseLatest = resolve; }));
    const before = fetchCodingAgentCommands('thread-abc');
    codingAgentSessionVersion.value++;
    const after = fetchCodingAgentCommands('thread-abc');
    await vi.waitFor(() => expect(mockFetch).toHaveBeenCalledTimes(2));

    releaseStale(Response.json({ current_model: 'old' }));
    await before;
    const shared = fetchCodingAgentCommands('thread-abc');
    releaseLatest(Response.json({ current_model: 'new' }));
    await expect(Promise.all([after, shared])).resolves.toEqual([
      { current_model: 'new' }, { current_model: 'new' },
    ]);
    expect(mockFetch).toHaveBeenCalledTimes(2);
  });
});

describe('checkHealth returns a discriminated Loadable shape', () => {
  let mockFetch: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    mockFetch = vi.fn();
    globalThis.fetch = mockFetch as unknown as typeof fetch;
  });

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('returns failed (no httpCode) when fetch throws a transport error', async () => {
    mockFetch.mockRejectedValueOnce(new TypeError('Failed to fetch'));

    const result = await checkHealth();

    expect(result.status).toBe('failed');
    if (result.status === 'failed') {
      expect(result.httpCode).toBeUndefined();
      expect(result.error).toMatch(/Failed to fetch/i);
    }
  });

  it('returns failed with httpCode when the engine returns a 5xx', async () => {
    mockFetch.mockResolvedValueOnce(new Response('boom', { status: 503 }));

    const result = await checkHealth();

    expect(result.status).toBe('failed');
    if (result.status === 'failed') {
      expect(result.httpCode).toBe(503);
    }
  });

  it('returns loaded with the parsed body when the engine answers 200', async () => {
    const body = {
      status: 'ok',
      workspace: 'dev',
      workspace_path: '/tmp/dev',
      started_at: '2026-05-16T00:00:00Z',
    };
    mockFetch.mockResolvedValueOnce(new Response(JSON.stringify(body), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    }));

    const result = await checkHealth();

    expect(result.status).toBe('loaded');
    if (result.status === 'loaded') {
      expect(result.data.workspace).toBe('dev');
      expect(result.data.workspace_path).toBe('/tmp/dev');
      expect(result.data.started_at).toBe('2026-05-16T00:00:00Z');
    }
  });

  it('returns stopped when the gateway marks its 503 as a stopped workspace', async () => {
    mockFetch.mockResolvedValueOnce(new Response("workspace 'dev' is stopped", {
      status: 503,
      headers: { 'x-lucidos-workspace-state': 'stopped' },
    }));

    expect(await checkHealth()).toEqual({ status: 'stopped' });
  });

  it('does not read an unmarked 503 as stopped', async () => {
    mockFetch.mockResolvedValueOnce(new Response('booting', { status: 503 }));

    const result = await checkHealth();

    expect(result.status).toBe('failed');
  });

  it('transport failure and HTTP failure are distinguishable to the caller', async () => {
    mockFetch.mockRejectedValueOnce(new TypeError('Failed to fetch'));
    const transport = await checkHealth();

    mockFetch.mockResolvedValueOnce(new Response('', { status: 500 }));
    const http = await checkHealth();

    expect(transport.status).toBe('failed');
    expect(http.status).toBe('failed');
    if (transport.status === 'failed' && http.status === 'failed') {
      expect(transport.httpCode).toBeUndefined();
      expect(http.httpCode).toBe(500);
    }
  });
});
