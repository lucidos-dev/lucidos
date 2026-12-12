// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { panelOverlay } from '../../../store/store';
import { InlineForm } from '../InlineForm';

const host = document.createElement('div');

afterEach(() => {
  act(() => { render(null, host); });
  panelOverlay.value = null;
});

const open = (subject: string, body: string, to = ['reader@example.test']) => act(() => {
  panelOverlay.value = { type: 'form', form: { type: 'email-confirm', request: {
    account: 'mail', from: 'sender@example.test', to, subject, body,
  } } };
  render(<InlineForm />, host);
});

it.each([':', '|', '\n', '\0', ','])('seeds a new draft when fields would collide under a %j join', async (sep) => {
  const subject = () => host.querySelector<HTMLInputElement>('.email-confirm input[type="text"]');
  await open(`Report${sep}part`, 'one');
  await vi.waitFor(() => expect(host.querySelector('textarea')?.value).toBe('one'));
  await act(() => {
    subject()!.value = 'My unsent edit';
    subject()!.dispatchEvent(new Event('input', { bubbles: true }));
  });

  await open('Report', `part${sep}one`);
  expect(subject()?.value).toBe('Report');
  expect(host.querySelector('textarea')?.value).toBe(`part${sep}one`);
});

it('seeds a new draft when recipient arrays would collide under a flat join', async () => {
  const subject = () => host.querySelector<HTMLInputElement>('.email-confirm input[type="text"]');
  await open('Update', 'Body', ['a@example.test', 'b@example.test']);
  await vi.waitFor(() => expect(subject()?.value).toBe('Update'));
  await act(() => {
    subject()!.value = 'My unsent edit';
    subject()!.dispatchEvent(new Event('input', { bubbles: true }));
  });

  await open('Update', 'Body', ['a@example.test,b@example.test']);
  expect(subject()?.value).toBe('Update');
});
