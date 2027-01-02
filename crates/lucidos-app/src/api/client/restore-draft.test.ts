import { afterEach, expect, it, vi } from 'vitest';
import { createRecoveredDraft } from './threads';
import { sha256Hex } from '../../utils/sha256Hex';
import * as imageTranscode from '../../utils/imageTranscode';
vi.mock('../../utils/sha256Hex', () => ({ sha256Hex: vi.fn(async () => 'b'.repeat(64)) }));

const originalFetch = globalThis.fetch;
afterEach(() => { globalThis.fetch = originalFetch; vi.restoreAllMocks(); });

it('creates recovered content and selections together, fenced by generation', async () => {
  const fetch = vi.fn().mockResolvedValue(new Response('{}'));
  globalThis.fetch = fetch;
  await createRecoveredDraft('fresh', 'generation', {
    threadId: 'archived',
    draft: { text: 'keep', image_hashes: ['a'.repeat(64)], mode: 'lucidos' },
    selection: { model: 'example-model' },
  });
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls[0][1].headers).toMatchObject({ 'x-lucidos-restore-generation': 'generation' });
  expect(JSON.parse(fetch.mock.calls[0][1].body)).toEqual({
    id: 'fresh', mode: 'lucidos',
    recovered_compose: { generation: 'generation', text: 'keep',
      image_hashes: ['a'.repeat(64)], selection: { model: 'example-model' } },
  });
});

it('leaves a lost response to durable recovery, without a transport retry', async () => {
  const fetch = vi.fn().mockRejectedValue(new TypeError('Load failed'));
  globalThis.fetch = fetch;
  await expect(createRecoveredDraft('fresh', 'generation', {
    threadId: 'archived', draft: { text: 'keep', image_hashes: [], mode: 'lucidos' }, selection: {},
  })).rejects.toThrow('Load failed');
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('transports photo-sized pending bytes and deduplicates landed hashes in the atomic create', async () => {
  const bytes = new Uint8Array(2 * 1024 * 1024).map((_, index) => index % 251);
  const fetch = vi.fn().mockResolvedValue(new Response('{}'));
  globalThis.fetch = fetch;
  await createRecoveredDraft('fresh', 'generation', {
    threadId: 'archived', draft: { text: 'with image', image_hashes: ['b'.repeat(64)], mode: null }, selection: {},
    uploads: [{ localId: 'image', threadId: 'archived', name: 'image.png', mime: 'image/png',
      bytes: bytes.buffer, size: bytes.length, createdAt: 0, ownerId: 'old-page', landedHash: 'b'.repeat(64) }],
  });
  expect(fetch).toHaveBeenCalledTimes(1);
  const body = JSON.parse(fetch.mock.calls[0][1].body);
  expect(body.recovered_images).toHaveLength(1);
  expect(body.recovered_images[0].hash).toBe('b'.repeat(64));
  const decoded = Uint8Array.from(atob(body.recovered_images[0].base64), char => char.charCodeAt(0));
  expect(decoded.length === bytes.length && decoded.every((byte, index) => byte === bytes[index])).toBe(true);
  expect(body.recovered_compose.image_hashes).toEqual(['b'.repeat(64)]);
});

it('rasterizes an unlanded SVG captured before its upload finished preparing', async () => {
  const rendered = new File([new Uint8Array([137, 80, 78, 71])], 'image.png', { type: 'image/png' });
  const prepare = vi.spyOn(imageTranscode, 'prepareImageForUpload')
    .mockResolvedValueOnce({ file: rendered, localPreviewUsable: true });
  const original = new TextEncoder().encode('<svg xmlns="http://www.w3.org/2000/svg"/>');
  const fetch = vi.fn().mockResolvedValue(new Response('{}'));
  globalThis.fetch = fetch;
  await createRecoveredDraft('fresh', 'generation', {
    threadId: 'archived', draft: { text: 'with image', image_hashes: [], mode: null }, selection: {},
    uploads: [{ localId: 'image', threadId: 'archived', name: 'image.svg', mime: '',
      bytes: original.buffer, size: original.length, createdAt: 0, ownerId: 'old-page' }],
  });
  expect(prepare.mock.calls[0]?.[0].type).toBe(imageTranscode.SVG_MIME);
  expect(JSON.parse(fetch.mock.calls[0][1].body).recovered_images)
    .toEqual([{ hash: 'b'.repeat(64), base64: 'iVBORw==' }]);
});

it('rasterizes an unlanded SVG with a leading comment identified by MIME or .svg name', async () => {
  const rendered = new File([new Uint8Array([137, 80, 78, 71])], 'icon.png', { type: 'image/png' });
  const prepare = vi.spyOn(imageTranscode, 'prepareImageForUpload')
    .mockResolvedValue({ file: rendered, localPreviewUsable: true });
  const original = new TextEncoder().encode('<!-- comment --><svg xmlns="http://www.w3.org/2000/svg"/>');
  const fetch = vi.fn().mockResolvedValue(new Response('{}'));
  globalThis.fetch = fetch;
  await createRecoveredDraft('fresh', 'generation', {
    threadId: 'archived', draft: { text: 'with comment svg', image_hashes: [], mode: null }, selection: {},
    uploads: [{ localId: 'image', threadId: 'archived', name: 'icon.svg', mime: '',
      bytes: original.buffer, size: original.length, createdAt: 0, ownerId: 'old-page' }],
  });
  expect(prepare).toHaveBeenCalledTimes(1);
  expect(prepare.mock.calls[0]?.[0].type).toBe(imageTranscode.SVG_MIME);
  expect(JSON.parse(fetch.mock.calls[0][1].body).recovered_images)
    .toEqual([{ hash: 'b'.repeat(64), base64: 'iVBORw==' }]);
});

it('refuses corrupt retained bytes before posting or acknowledging a draft', async () => {
  const fetch = vi.fn();
  globalThis.fetch = fetch;
  await expect(createRecoveredDraft('fresh', 'generation', {
    threadId: 'archived', draft: { text: '', image_hashes: [], mode: null }, selection: {},
    uploads: [{ localId: 'image', threadId: 'archived', name: 'image.png', mime: 'image/png',
      bytes: new Uint8Array([1]).buffer, size: 1, createdAt: 0, ownerId: 'old-page', landedHash: 'a'.repeat(64) }],
  })).rejects.toThrow('hash mismatch');
  expect(fetch).not.toHaveBeenCalled();
  expect(sha256Hex).toHaveBeenCalled();
});

it('materializes retained inline unsent images without submitting the message', async () => {
  const fetch = vi.fn().mockResolvedValue(new Response('{}'));
  globalThis.fetch = fetch;
  await createRecoveredDraft('fresh', 'generation', {
    threadId: 'unsent:old', draft: { text: 'review first', image_hashes: [], mode: 'lucidos' }, selection: {},
    unsentMessage: { eventId: 'old', threadId: 'archived',
      body: { mode: 'human', message: 'review first', images: [{ base64: 'AQ==', mime_type: 'image/png' }] },
      settlement: { kind: 'raw-new' }, sentAt: '', phase: 'unsent', failedRetries: 0, ownerId: 'old-page' },
  });
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls[0][0]).toMatch(/\/threads$/);
  const body = JSON.parse(fetch.mock.calls[0][1].body);
  expect(body.recovered_images).toEqual([{ hash: 'b'.repeat(64), base64: 'AQ==' }]);
  expect(body.recovered_compose.image_hashes).toEqual(['b'.repeat(64)]);
  expect(body.recovered_compose.text).toBe('review first');
});
