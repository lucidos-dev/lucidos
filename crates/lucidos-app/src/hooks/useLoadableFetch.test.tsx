// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { useLoadableFetch } from './useLoadableFetch';

const host = document.createElement('div');
afterEach(() => act(() => render(null, host)));

it('runs on dependency changes, ignores fresh callback identities and discards a superseded result', async () => {
  const pending = new Map<string, (value: string) => void>();
  const fetcher = vi.fn((id: string) => new Promise<string>(resolve => pending.set(id, resolve)));
  const settled = vi.fn();
  function Probe({ id }: { id: string }) {
    const { loadable } = useLoadableFetch(() => fetcher(id), [id], { onSettled: settled });
    return <span>{loadable.status === 'loaded' ? loadable.data : loadable.status}</span>;
  }
  await act(() => render(<Probe id="old" />, host));
  await act(() => render(<Probe id="old" />, host));
  expect(fetcher.mock.calls).toEqual([['old']]);
  await act(() => render(<Probe id="new" />, host));
  expect(fetcher.mock.calls).toEqual([['old'], ['new']]);
  await act(() => pending.get('new')!('current'));
  await act(() => pending.get('old')!('stale'));
  expect(host.textContent).toBe('current');
  expect(settled).toHaveBeenCalledTimes(1);
});
