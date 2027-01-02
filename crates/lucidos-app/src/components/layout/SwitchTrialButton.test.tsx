// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

const openInWorkspace = vi.hoisted(() => vi.fn());
vi.mock('../../store/openInWorkspace', () => ({ openInWorkspace }));
import { mountBoundViews, showBoundViews, unmountBoundViews } from '../../store/boundViews';
import { focusedThreadId } from '../../store/store';
import { SwitchTrialButton } from './SwitchTrialButton';

const box = [{}] as unknown as DOMRectList;

it.each([
  ['stayed', async () => {}, /^Did not switch$/],
  ['switched', async () => { unmountBoundViews(); mountBoundViews(); showBoundViews(); }, /^Readable after \d+ ms$/],
])('reports a time only when the page %s', async (_what, open, says) => {
  vi.spyOn(HTMLElement.prototype, 'getClientRects').mockReturnValue(box);
  document.body.innerHTML = '<textarea class="prompt-textarea"></textarea><div></div>';
  focusedThreadId.value = '11111111-1111-4111-8111-111111111111';
  openInWorkspace.mockImplementationOnce(open);
  const host = document.body.lastElementChild!;
  act(() => render(<SwitchTrialButton />, host));
  act(() => { host.querySelector('button')!.click(); });
  await vi.waitFor(() => { expect(host.textContent).toMatch(says); });
  act(() => render(null, host));
});
