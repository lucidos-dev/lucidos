import { afterEach, describe, expect, it, vi } from 'vitest';

const routeState = vi.hoisted(() => ({ workspaceId: 'notes' as string | null }));
const approvalSpy = vi.hoisted(() => ({
  calls: [] as Array<{
    cardKind: string;
    threadId: string;
    cardOrRequestId: string;
    decision: string;
  }>,
}));

vi.mock('../../utils/basePath', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../utils/basePath')>()),
  get WORKSPACE_ID() {
    return routeState.workspaceId;
  },
}));

vi.mock('../../store/approvalKey', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../store/approvalKey')>();
  return {
    ...actual,
    fetchWithOwnerApproval: vi.fn(
      (
        binding: {
          cardKind: string;
          threadId: string;
          cardOrRequestId: string;
          decision: string;
        },
        doFetch: (headers: Record<string, string>) => Promise<Response>,
      ) => {
        approvalSpy.calls.push(binding);
        return doFetch({
          'x-lucidos-approval-key-id': 'ak_test',
          'x-lucidos-approval-nonce': 'nonce-1',
          'x-lucidos-approval-timestamp': '1700000000',
          'x-lucidos-approval-signature': 'sig-1',
        });
      },
    ),
  };
});

import { sha256Bytes } from '../../utils/hmacSha256';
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
  approvalSpy.calls = [];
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

  it('routes remote workspace options, send, and download over the admin hop with the parsed slug and pairing id', async () => {
    routeState.workspaceId = 'review@cloud';
    const fetchMock = mockFetch(() => Promise.resolve(Response.json(sampleOptions)));
    fetchMock
      .mockResolvedValueOnce(
        Response.json(sampleOptions, {
          headers: { 'x-lucidos-remote-pairing-id': 'pairing-cloud-1' },
        }),
      )
      .mockResolvedValueOnce(Response.json(sampleSent))
      .mockResolvedValueOnce(
        new Response(new Uint8Array([4, 5, 6, 7]), {
          status: 200,
          headers: { 'Content-Type': 'application/zstd' },
        }),
      );

    const opts = await diagnosticOptions(false);
    expect(opts).toEqual({ ...sampleOptions, source_pairing_id: 'pairing-cloud-1' });
    expect(await sendDiagnostics(sampleDraft, opts.source_pairing_id)).toEqual(sampleSent);
    const blob = await downloadDiagnostics(sampleDraft, opts.source_pairing_id);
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
    expect(approvalSpy.calls.map((c) => c.threadId)).toEqual([
      'review@pairing-cloud-1',
      'review@pairing-cloud-1',
    ]);
  });

  it('refuses remote diagnostic submit without a resolved source pairing id', async () => {
    routeState.workspaceId = 'review@cloud';
    const fetchMock = mockFetch(() => Promise.resolve(Response.json(sampleSent)));

    await expect(sendDiagnostics(sampleDraft)).rejects.toThrow(
      'The remote gateway pairing identity is unavailable. Reopen diagnostics and try again.',
    );
    await expect(downloadDiagnostics(sampleDraft)).rejects.toThrow(
      'The remote gateway pairing identity is unavailable. Reopen diagnostics and try again.',
    );
    expect(fetchMock).not.toHaveBeenCalled();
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

    mockFetch(() =>
      Promise.resolve(
        Response.json(sampleOptions, {
          headers: { 'x-lucidos-remote-pairing-id': 'pairing-cloud-1' },
        }),
      ),
    );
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
    await sendDiagnostics(sampleDraft, 'pairing-cloud-1');
    const remoteSubmitMs = nextTimeoutMs();

    mockFetch(() =>
      Promise.resolve(
        new Response(new Uint8Array([1, 2]), {
          status: 200,
          headers: { 'Content-Type': 'application/octet-stream' },
        }),
      ),
    );
    await downloadDiagnostics(sampleDraft, 'pairing-cloud-1');
    const remoteDownloadMs = nextTimeoutMs();

    expect(localOptionsMs).toBeGreaterThan(0);
    expect(remoteOptionsMs).toBeGreaterThan(localOptionsMs);
    expect(localSubmitMs).toBeGreaterThan(localOptionsMs);
    expect(remoteSubmitMs).toBeGreaterThan(localSubmitMs);
    expect(remoteDownloadMs).toBe(remoteSubmitMs);
  });

  it('binds send and download approvals to the exact body digest while leaving options unsigned', async () => {
    routeState.workspaceId = 'notes';
    const fetchMock = mockFetch(() => Promise.resolve(Response.json(sampleOptions)));
    fetchMock
      .mockResolvedValueOnce(Response.json(sampleOptions))
      .mockResolvedValueOnce(Response.json(sampleSent))
      .mockResolvedValueOnce(
        new Response(new Uint8Array([1, 2]), {
          status: 200,
          headers: { 'Content-Type': 'application/octet-stream' },
        }),
      );

    await diagnosticOptions(true);
    expect(approvalSpy.calls).toHaveLength(0);
    expect(fetchMock.mock.calls[0][1]?.headers).toBeUndefined();

    await sendDiagnostics(sampleDraft);
    await downloadDiagnostics(sampleDraft);

    const expectedBody = JSON.stringify({ ...sampleDraft, source: 'notes' });
    const digest = sha256Bytes(new TextEncoder().encode(expectedBody));
    const expectedHex = Array.from(digest, (b) => b.toString(16).padStart(2, '0')).join('');

    expect(approvalSpy.calls).toEqual([
      {
        cardKind: 'diagnostic-send',
        threadId: 'notes',
        cardOrRequestId: expectedHex,
        decision: 'send',
      },
      {
        cardKind: 'diagnostic-download',
        threadId: 'notes',
        cardOrRequestId: expectedHex,
        decision: 'download',
      },
    ]);
    expect(fetchMock.mock.calls[1][1].headers).toMatchObject({
      'Content-Type': 'application/json',
      Accept: 'application/x-ndjson',
      'x-lucidos-approval-key-id': 'ak_test',
      'x-lucidos-approval-signature': 'sig-1',
    });
    expect(fetchMock.mock.calls[2][1].headers).toMatchObject({
      'Content-Type': 'application/json',
      'x-lucidos-approval-key-id': 'ak_test',
      'x-lucidos-approval-signature': 'sig-1',
    });
    expect(new Headers(fetchMock.mock.calls[2][1].headers).has('Accept')).toBe(false);
  });

  it('reads stages across chunks before the terminal result and does not wait for EOF', async () => {
    routeState.workspaceId = 'review@cloud';
    let stream!: ReadableStreamDefaultController<Uint8Array>;
    const body = new ReadableStream<Uint8Array>({ start: controller => { stream = controller; } });
    mockFetch(async () => new Response(body, { headers: { 'Content-Type': 'application/x-ndjson; charset=utf-8' } }));
    const onStage = vi.fn();
    const sent = sendDiagnostics(sampleDraft, 'pairing-cloud-1', onStage);
    void sent.catch(() => {});
    const encoder = new TextEncoder();
    stream.enqueue(encoder.encode('{"type":"stage","stage":"collec'));
    stream.enqueue(encoder.encode('ting"}\n{"type":"stage","stage":"uploading"}\n'));
    await vi.waitFor(() => expect(onStage.mock.calls).toEqual([['collecting'], ['uploading']]));

    const result = { ...sampleSent, destination: 'Équipe' };
    const terminal = encoder.encode(`${JSON.stringify({ type: 'done', result })}\n`);
    const withinCodePoint = terminal.indexOf(encoder.encode('É')[0]) + 1;
    stream.enqueue(terminal.subarray(0, withinCodePoint));
    stream.enqueue(terminal.subarray(withinCodePoint));
    await expect(sent).resolves.toEqual(result);
  });

  it.each([false, true, undefined])('keeps the wire delivery flag (changed: %s) on streamed errors', async changed => {
    const error = 'Could not upload the bundle.';
    mockFetch(async () => new Response(`${JSON.stringify({ type: 'error', status: 502, error, changed })}\n`, {
      headers: { 'Content-Type': 'application/x-ndjson' },
    }));
    await expect(sendDiagnostics(sampleDraft)).rejects.toMatchObject({
      name: 'ApiError', httpCode: 502, reason: error,
      body: { error, ...(changed === undefined ? {} : { changed }) },
    });
  });

  it.each([
    '{"type":"stage","stage":"uploading"}\n',
    `${JSON.stringify({ type: 'done', result: sampleSent })}`,
    '{"type":"done","result":{}}\n',
    '{"type":"error","status":400,"error":"failed","changed":"false"}\n',
    'not json\n',
  ])('rejects a malformed or incomplete stream: %s', async frames => {
    mockFetch(async () => new Response(frames, { headers: { 'Content-Type': 'application/x-ndjson' } }));
    await expect(sendDiagnostics(sampleDraft)).rejects.toThrow(/diagnostic.*progress/i);
  });
});
