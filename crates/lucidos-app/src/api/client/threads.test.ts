import { afterEach, describe, expect, it, vi } from 'vitest';
import { blobPreviewUrl, putComposeOnThread } from './threads';

const writeCompose = () => putComposeOnThread('thread-1', 'draft', [], 'lucidos', undefined, 7);

afterEach(() => vi.unstubAllGlobals());

describe('putComposeOnThread', () => {
  it('sends the epoch fence without clearing an omitted selection', async () => {
    const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(new Response('{}'));
    vi.stubGlobal('fetch', fetchMock);

    await writeCompose();

    expect(JSON.parse(String(fetchMock.mock.calls[0][1]?.body))).toEqual({
      text: 'draft', image_hashes: [], mode: 'lucidos', compose_epoch: 7,
    });
  });

  it('returns a stale result with the epoch the engine actually reported', async () => {
    vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValue(new Response(JSON.stringify({
      summary_version: 12, compose_epoch: 8, text: 'newer draft', image_hashes: [],
    }), { status: 412 })));

    await expect(writeCompose()).resolves.toMatchObject({ status: 'stale', report: { epoch: 8, revision: 12, text: 'newer draft' } });
  });

  it.each([undefined, null, '8'])('treats a 412 with epoch %s as a refusal, not a stale report', async (compose_epoch) => {
    vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValue(new Response(JSON.stringify({
      summary_version: 12, compose_epoch, error: 'Missing compose fence',
    }), { status: 412 })));

    await expect(writeCompose()).rejects.toMatchObject({ reason: 'Missing compose fence' });
  });
});

it('points image consumers at the browser-safe blob preview, not the original', () => {
  expect(blobPreviewUrl('example')).toMatch(/\/blobs\/example\/preview$/);
});
