// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { sendEmailConfirmed } from '../../../api/client';
import { panelOverlay } from '../../../store/store';
import type { EmailConfirmForm } from '../../../store/store';
import { EmailConfirmModal } from '../EmailConfirmModal';

vi.mock('../../../api/client', async (importOriginal) => ({
  ...await importOriginal<typeof import('../../../api/client')>(),
  sendEmailConfirmed: vi.fn(),
}));

const draft: EmailConfirmForm = {
  type: 'email-confirm',
  request: {
    to: ['recipient@example.com'], subject: 'Report', body: 'Draft body',
    account: 'work', from: 'sender@example.com',
  },
};

let host: HTMLDivElement;
let resolveSend: (result: { success: boolean }) => void;

beforeEach(() => {
  host = document.createElement('div');
  document.body.append(host);
  panelOverlay.value = { type: 'form', form: draft };
  const pending = new Promise<{ success: boolean }>(resolve => { resolveSend = resolve; });
  vi.mocked(sendEmailConfirmed).mockReset().mockReturnValue(pending);
  act(() => { render(<EmailConfirmModal />, host); });
});

afterEach(() => {
  act(() => { render(null, host); });
  panelOverlay.value = null;
  host.remove();
});

it('sends only once when two clicks arrive before the disabled button renders', async () => {
  const send = host.querySelector<HTMLButtonElement>('.btn-save')!;
  act(() => {
    send.click();
    expect(send.disabled).toBe(false);
    send.click();
  });
  const calls = vi.mocked(sendEmailConfirmed).mock.calls.length;
  expect(send.disabled).toBe(true);
  await act(async () => { resolveSend({ success: true }); });
  expect(calls).toBe(1);
  expect(host.querySelector('.panel-receipt-badge')?.textContent).toBe('Sent');
});

it('does not replace a different form when an earlier send succeeds', async () => {
  act(() => { host.querySelector<HTMLButtonElement>('.btn-save')!.click(); });
  const replacement: EmailConfirmForm = { ...draft, request: { ...draft.request, subject: 'Another report' } };
  const overlay = { type: 'form', form: replacement } as const;
  act(() => { panelOverlay.value = overlay; });
  await act(async () => { resolveSend({ success: true }); });
  expect(panelOverlay.value).toBe(overlay);
  expect(host.querySelector('.panel-receipt-badge')).toBeNull();
});
