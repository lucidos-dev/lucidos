import { afterEach, expect, it, vi } from 'vitest';
import { cancelChat } from './chat';

function replyWith(body: string) {
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValue(new Response(body)));
}

afterEach(() => vi.unstubAllGlobals());

it('accepts a legacy stop acknowledgement with no body', async () => {
  replyWith('');
  await expect(cancelChat('thread-1')).resolves.toEqual({
    canceled: true, taken_back_messages: [], failed_take_back_ids: [],
  });
});

it('returns taken-back messages rather than treating a content-bearing reply as empty', async () => {
  const messages = [{ thread_id: 'thread-1', id: 'queued-1', text: 'keep this draft', image_hashes: [],
    compose: { compose_epoch: 2, summary_version: 3 } }];
  replyWith(JSON.stringify({ canceled: true, taken_back_messages: messages, failed_take_back_ids: ['queued-2'] }));

  await expect(cancelChat('thread-1')).resolves.toEqual({
    canceled: true, taken_back_messages: messages, failed_take_back_ids: ['queued-2'],
  });
});

it('rejects a truncated take-back reply rather than reporting an empty success', async () => {
  replyWith('{"taken_back_messages":[');
  await expect(cancelChat('thread-1')).rejects.toBeInstanceOf(SyntaxError);
});
