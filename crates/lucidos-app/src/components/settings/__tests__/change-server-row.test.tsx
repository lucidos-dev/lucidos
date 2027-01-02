// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ChangeServerRow } from '../ChangeServerRow';
import { GatewayAccessPage } from '../GatewayGroupPages';
import { getSettingsSearchResults } from '../../search/searchIndex';
import { toasts } from '../../../store/store';
import { installFakeIosShell, type FakeIosShell } from '../../../utils/__tests__/fakeIosShell';

let shell: FakeIosShell | null = null;
let host: HTMLElement;

const tap = () => act(async () => host.querySelector<HTMLButtonElement>('.this-app-card button')!.click());
const searchIds = () => getSettingsSearchResults('change server', 20).map(({ id }) => id);

beforeEach(() => {
  toasts.value = [];
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  act(() => render(null, host));
  host.remove();
  shell?.remove();
  shell = null;
  toasts.value = [];
  vi.unstubAllGlobals();
});

it('is absent outside the shell, from the page and from search', () => {
  act(() => render(<ChangeServerRow />, host));
  expect(host.innerHTML).toBe('');
  expect(searchIds()).not.toContain('access:this-app');
});

it('leads the Access page in the shell and names the server', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => { throw new Error('gateway unavailable'); }));
  shell = installFakeIosShell();
  await act(async () => render(<GatewayAccessPage />, host));
  expect(host.firstElementChild!.classList.contains('this-app-card')).toBe(true);
  expect(host.firstElementChild!.textContent).toBe(`This app${location.host}Change server`);
  expect(searchIds()).toContain('access:this-app');
});

it('asks the shell on one tap, with no confirmation', async () => {
  shell = installFakeIosShell();
  act(() => render(<ChangeServerRow />, host));
  await tap();
  expect(shell.posted).toEqual([{ type: 'change-server-requested' }]);
  expect(toasts.value).toEqual([]);
});

it.each([
  ['refuses', () => ({ type: 'refused' })],
  ['fails', () => { throw new Error('gone'); }],
])('says so when the shell %s', async (_case, answer) => {
  shell = installFakeIosShell(answer);
  act(() => render(<ChangeServerRow />, host));
  await tap();
  await vi.waitFor(() => expect(toasts.value).toHaveLength(1));
  expect(toasts.value[0].type).toBe('error');
});
