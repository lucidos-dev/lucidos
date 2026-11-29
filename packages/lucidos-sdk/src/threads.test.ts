import { describe, it, expect, vi, beforeEach } from 'vitest';
import { threads } from './threads';

const asked: string[] = [];

vi.mock('./_fetch', () => ({
  request: (path: string) => {
    asked.push(path);
    return Promise.resolve({ state: 'working', status: 'running', as_of: '2026-11-13T16:43:15Z' });
  },
}));

beforeEach(() => {
  asked.length = 0;
});

describe('threads.liveness', () => {
  it('reads the one thread route, with the id escaped', async () => {
    const got = await threads.liveness('a/b');
    expect(asked).toEqual(['/threads/a%2Fb/liveness']);
    expect(got.state).toBe('working');
  });
});

it('sends liveness ids as a comma-separated query', async () => {
  await threads.livenessBatch(['a', 'b']);
  expect(asked).toEqual(['/threads/liveness?ids=a%2Cb']);
});

it('uses the same parents filter for list and count', async () => {
  await threads.list({ parents: ['a', 'b'] });
  await threads.count({ parents: ['a', 'b'] });
  expect(asked).toEqual(['/threads/list?parents=a%2Cb', '/threads/count?parents=a%2Cb']);
});

it('forwards a blank status for validation but leaves a blank source unset', async () => {
  const filters = { status: '', source: '' };
  await threads.list(filters);
  await threads.count(filters);
  expect(asked).toEqual(['/threads/list?status=', '/threads/count?status=']);
});
