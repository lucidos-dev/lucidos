// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { DASHBOARD_SETTLE_FUSE_MS, useDashboardSettled } from '../useDashboardSettled';

const host = document.createElement('div');
let report: ReturnType<typeof useDashboardSettled>['report'];
const keys = ['widget'];

function Probe({ hidden }: { hidden: boolean }) {
  const state = useDashboardSettled(true, hidden, keys);
  report = state.report;
  return <div>{state.settled ? 'settled' : 'waiting'}</div>;
}

afterEach(() => {
  render(null, host);
  vi.useRealTimers();
});

it('ignores hidden reports and the hidden fuse, then stays settled through a reload', () => {
  vi.useFakeTimers();
  act(() => { render(<Probe hidden />, host); });
  act(() => { report('widget', 'revealed'); });
  act(() => { vi.advanceTimersByTime(DASHBOARD_SETTLE_FUSE_MS); });
  expect(host.textContent).toBe('waiting');

  act(() => { render(<Probe hidden={false} />, host); });
  expect(host.textContent).toBe('waiting');

  act(() => { report('widget', 'revealed'); });
  expect(host.textContent).toBe('settled');
  act(() => { report('widget', 'loading'); });
  expect(host.textContent).toBe('settled');
});
