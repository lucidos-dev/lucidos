// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { PairedGateway } from '../../../api/client/control';

const paired: PairedGateway = {
  id: 'pairing-1',
  label: 'Gateway A',
  paired_at: '2026-01-01T00:00:00Z',
  last_used_at: null,
  may_manage: true,
  may_control: false,
  may_admin: false,
  remote_starts: 'deny',
};

const { setGrant, mint, listed } = vi.hoisted(() => ({
  setGrant: vi.fn(async (_id: string, _grant: string, _on: boolean): Promise<unknown> => undefined),
  mint: vi.fn(async () => ({ code: 'secret-example', expires_in_secs: 600 })),
  listed: { rows: [] as PairedGateway[] },
}));

vi.mock('../../../api/client/control', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client/control')>()),
  listPairedGateways: vi.fn(async () => listed.rows),
  setPairedGatewayGrant: setGrant,
  mintGatewayPairingCode: mint,
}));

vi.mock('../../../store/store', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/store')>()),
  showConfirm: vi.fn(async () => true),
}));

import { PairGatewaySection } from '../GatewayPairingSections';

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  setGrant.mockClear();
  mint.mockClear();
  listed.rows = [paired];
});

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
});

const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 0)); });
const mount = async () => {
  act(() => { render(<PairGatewaySection available target={{ kind: 'none' }} />, host); });
  await settle();
};
const button = (text: string, scope: ParentNode = host) =>
  [...scope.querySelectorAll('button')].find((b) => b.textContent === text)!;
const toggle = (label: string, scope: ParentNode = host) =>
  [...scope.querySelectorAll('input')].find((input) => input.getAttribute('aria-label') === label)!;
const starts = (scope: ParentNode = host) => scope.querySelector<HTMLButtonElement>('button[aria-label="Thread starts"]')!;
const setOn = (input: HTMLInputElement) => act(() => {
  input.checked = true;
  input.dispatchEvent(new Event('change', { bubbles: true }));
});
const cards = () => [...host.querySelectorAll('.gateway-pairing-card')];

describe('paired gateway permissions', () => {
  it('lists existing pairings first and only opens a new card on Add gateway', async () => {
    await mount();
    const add = button('+ Add gateway');
    expect(host.textContent).toContain('Paired gateways');
    expect(add?.getAttribute('aria-expanded')).toBe('false');
    expect(cards()).toHaveLength(1);
    expect(cards()[0].textContent).toContain('Permissions for Gateway A');
    expect(cards()[0].compareDocumentPosition(add) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    act(() => { add.click(); });
    expect(cards()).toHaveLength(2);
    expect(cards()[1].textContent).toContain('New gateway pairing');
    expect(button('Cancel', cards()[1])).toBeDefined();
    expect(button('Create secret', cards()[1])).toBeDefined();
  });

  it('turns the workspace grant on from its own toggle, beside users and devices', async () => {
    await mount();
    expect(toggle('Users & devices').checked).toBe(true);
    const control = toggle('Workspaces');
    expect(control.checked).toBe(false);
    setOn(control);
    await settle();
    expect(setGrant).toHaveBeenCalledWith('pairing-1', 'control', true);
  });

  it('locks both implied grants on while the pairing holds admin', async () => {
    listed.rows = [{ ...paired, may_manage: false, may_admin: true }];
    await mount();
    expect(toggle('Admin').checked).toBe(true);
    for (const label of ['Users & devices', 'Workspaces']) {
      expect(toggle(label).checked).toBe(true);
      expect(toggle(label).disabled).toBe(true);
    }
  });

  it('mints with the explicit grants and chosen thread-start policy, then can close the secret', async () => {
    listed.rows = [];
    await mount();
    act(() => { button('+ Add gateway').click(); });
    expect(starts().querySelector('.dropdown-sizer > span:first-child')?.textContent).toBe('Ask me');
    setOn(toggle('Admin'));
    expect(toggle('Workspaces').checked).toBe(true);
    expect(toggle('Workspaces').disabled).toBe(true);
    act(() => { starts().click(); });
    const allowed = [...document.querySelectorAll<HTMLElement>('.dropdown-option-label')]
      .find((item) => item.textContent === 'Allowed')!;
    act(() => { allowed.click(); });
    act(() => { button('Create secret').click(); });
    await settle();
    expect(mint).toHaveBeenCalledWith(['admin'], null, 'allow');
    expect(host.textContent).toContain('secret-example');
    act(() => { button('Close').click(); });
    expect(host.textContent).not.toContain('secret-example');
    expect(button('+ Add gateway')).toBeDefined();
  });

  it('resets unsaved permissions when the new pairing is canceled', async () => {
    listed.rows = [];
    await mount();
    act(() => { button('+ Add gateway').click(); });
    setOn(toggle('Admin'));
    act(() => { button('Cancel').click(); });
    expect(mint).not.toHaveBeenCalled();
    act(() => { button('+ Add gateway').click(); });
    expect(toggle('Admin').checked).toBe(false);
    act(() => { button('Create secret').click(); });
    await settle();
    expect(mint).toHaveBeenCalledWith([], null, 'ask');
  });
});
