import { afterEach, describe, expect, it, vi } from 'vitest';

const routeState = vi.hoisted(() => ({ workspaceId: 'notes' as string | null }));

vi.mock('../../utils/basePath', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../utils/basePath')>()),
  get WORKSPACE_ID() {
    return routeState.workspaceId;
  },
}));

import {
  diagnosticOptions,
  downloadDiagnostics,
  sendDiagnostics,
  type DiagnosticDraft,
  type DiagnosticOptions,
  type DiagnosticSent,
} from './diagnostics';

const originalFetch = globalThis.fetch;

const sampleOptions: DiagnosticOptions = {
  destinations: [
    {
      destination: { kind: 'maintainer' },
      label: 'Lucidos maintainers',
      consent: 'Encrypted diagnostic bundle',
      unavailable: null,
    },
  ],
  unreachable_gateways: [],
  note_max_chars: 1000,
  note_consent: 'Your note is included in the bundle.',
};

const sampleDraft: DiagnosticDraft = {
  destination: { kind: 'maintainer' },
  context: { thread_id: 'thread-1' },
  note: 'Something went wrong',
};

const sampleSent: DiagnosticSent = {
  destination: 'Lucidos maintainers',
  report_code: 'RPT-1234',
  recording: 'recorded',
};

function mockFetch(impl: () => Promise<Response>): ReturnType<typeof vi.fn> {
  const fn = vi.fn().mockImplementation(impl);
  globalThis.fetch = fn as unknown as typeof fetch;
  return fn;
}

afterEach(() => {
  globalThis.fetch = originalFetch;
  routeState.workspaceId = 'notes';
  vi.restoreAllMocks();
});

describe('diagnostics client', () => {
  it('routes local workspace options, send, and download to the local gateway', async () => {
    routeState.workspaceId = 'notes';
    const fetchMock = mockFetch(() => Promise.resolve(Response.json(sampleOptions)));
    fetchMock
      .mockResolvedValueOnce(Response.json(sampleOptions))
      .mockResolvedValueOnce(Response.json(sampleSent))
      .mockResolvedValueOnce(
        new Response(new Uint8Array([1, 2, 3]), {
          status: 200,
          headers: { 'Content-Type': 'application/octet-stream' },
        }),
      );

    expect(await diagnosticOptions(true)).toEqual(sampleOptions);
    expect(await sendDiagnostics(sampleDraft)).toEqual(sampleSent);
    const blob = await downloadDiagnostics(sampleDraft);
    expect(blob.size).toBe(3);

    expect(fetchMock.mock.calls[0][0]).toBe(
      '/~/api/v1/diagnostic-bundles/options?source=notes&contextual=true',
    );
    expect(fetchMock.mock.calls[1][0]).toBe('/~/api/v1/diagnostic-bundles/send');
    expect(JSON.parse(fetchMock.mock.calls[1][1].body)).toEqual({
      ...sampleDraft,
      source: 'notes',
    });
    expect(fetchMock.mock.calls[2][0]).toBe('/~/api/v1/diagnostic-bundles/download');
    expect(JSON.parse(fetchMock.mock.calls[2][1].body)).toEqual({
      ...sampleDraft,
      source: 'notes',
    });
  });

  it('routes remote workspace options, send, and download over the admin hop with the parsed slug', async () => {
    routeState.workspaceId = 'review@cloud';
    const fetchMock = mockFetch(() => Promise.resolve(Response.json(sampleOptions)));
    fetchMock
      .mockResolvedValueOnce(Response.json(sampleOptions))
      .mockResolvedValueOnce(Response.json(sampleSent))
      .mockResolvedValueOnce(
        new Response(new Uint8Array([4, 5, 6, 7]), {
          status: 200,
          headers: { 'Content-Type': 'application/zstd' },
        }),
      );

    expect(await diagnosticOptions(false)).toEqual(sampleOptions);
    expect(await sendDiagnostics(sampleDraft)).toEqual(sampleSent);
    const blob = await downloadDiagnostics(sampleDraft);
    expect(blob.size).toBe(4);

    expect(fetchMock.mock.calls[0][0]).toBe(
      '/~/api/v1/remote-gateways/cloud/admin/diagnostic-bundles/options?source=review&contextual=false',
    );
    expect(fetchMock.mock.calls[1][0]).toBe(
      '/~/api/v1/remote-gateways/cloud/admin/diagnostic-bundles/send',
    );
    expect(JSON.parse(fetchMock.mock.calls[1][1].body)).toEqual({
      ...sampleDraft,
      source: 'review',
    });
    expect(fetchMock.mock.calls[2][0]).toBe(
      '/~/api/v1/remote-gateways/cloud/admin/diagnostic-bundles/download',
    );
    expect(JSON.parse(fetchMock.mock.calls[2][1].body)).toEqual({
      ...sampleDraft,
      source: 'review',
    });
  });

  it('rejects outside a workspace without issuing a request', async () => {
    routeState.workspaceId = null;
    const fetchMock = mockFetch(() => Promise.resolve(new Response(null, { status: 200 })));

    await expect(diagnosticOptions(false)).rejects.toThrow(
      'Open a workspace to send diagnostics.',
    );
    await expect(sendDiagnostics(sampleDraft)).rejects.toThrow(
      'Open a workspace to send diagnostics.',
    );
    await expect(downloadDiagnostics(sampleDraft)).rejects.toThrow(
      'Open a workspace to send diagnostics.',
    );
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('rejects malformed workspace routes without issuing a request', async () => {
    routeState.workspaceId = 'bad@slug@extra';
    const fetchMock = mockFetch(() => Promise.resolve(new Response(null, { status: 200 })));

    await expect(diagnosticOptions(true)).rejects.toThrow(
      'Open a workspace to send diagnostics.',
    );
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('uses longer deadlines for remote diagnostics than local diagnostics', async () => {
    const timeoutSpy = vi.spyOn(AbortSignal, 'timeout');
    let seenCalls = 0;
    const nextTimeoutMs = (): number => {
      const calls = timeoutSpy.mock.calls;
      expect(calls.length).toBe(seenCalls + 1);
      seenCalls = calls.length;
      return calls[calls.length - 1][0];
    };

    mockFetch(() => Promise.resolve(Response.json(sampleOptions)));
    routeState.workspaceId = 'notes';
    await diagnosticOptions(false);
    const localOptionsMs = nextTimeoutMs();

    routeState.workspaceId = 'review@cloud';
    await diagnosticOptions(false);
    const remoteOptionsMs = nextTimeoutMs();

    mockFetch(() => Promise.resolve(Response.json(sampleSent)));
    routeState.workspaceId = 'notes';
    await sendDiagnostics(sampleDraft);
    const localSubmitMs = nextTimeoutMs();

    routeState.workspaceId = 'review@cloud';
    await sendDiagnostics(sampleDraft);
    const remoteSubmitMs = nextTimeoutMs();

    mockFetch(() =>
      Promise.resolve(
        new Response(new Uint8Array([1, 2]), {
          status: 200,
          headers: { 'Content-Type': 'application/octet-stream' },
        }),
      ),
    );
    await downloadDiagnostics(sampleDraft);
    const remoteDownloadMs = nextTimeoutMs();

    expect(localOptionsMs).toBeGreaterThan(0);
    expect(remoteOptionsMs).toBeGreaterThan(localOptionsMs);
    expect(localSubmitMs).toBeGreaterThan(localOptionsMs);
    expect(remoteSubmitMs).toBeGreaterThan(localSubmitMs);
    expect(remoteDownloadMs).toBe(remoteSubmitMs);
  });
});
