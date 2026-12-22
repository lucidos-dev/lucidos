import { afterEach, expect, it, vi } from 'vitest';
import { armEventHook } from './eventHooks';
import { updateModel } from './models';
import { mintPairingCode } from './pairing';
import { getCredentialValue, getEmailAccount, sendEmailConfirmed, setPreference } from './settings';
import { ensureThreadStarted } from './threads';
import { applyAllChanges, applyChange } from './changes';
import { stopClaudeCode } from './chat';
import { fetchInstallInventory } from './control';
import { isTransientFetchError } from './_core';
import { ApprovalAttestationCancelled } from '../../store/approvalPrompt';

vi.mock('../../store/approvalKey', async (original) => ({
  ...(await original<typeof import('../../store/approvalKey')>()),
  ensureAttestedApprovalKey: async () => { throw new ApprovalAttestationCancelled(); },
}));

function reply(body: unknown, status = 200) {
  const fetchMock = vi.fn<typeof fetch>().mockImplementation(async () => Response.json(body, { status }));
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it('arms the shown hook revision without fetching a fresher one and reports a stale revision', async () => {
  const fetchMock = reply({ error: 'Hook changed' }, 409);
  await expect(armEventHook({
    status: 'valid', slug: 'review', event_kind: 'thread', content_hash: 'shown-hash',
    definition: { name: 'Review', event_type: 'MessageReceived', script: 'review.sh' },
    arm_state: 'disarmed', armed: null, arm_refusal: null, remove_refusal: null,
  })).rejects.toMatchObject({ httpCode: 409, reason: 'Hook changed' });
  expect(fetchMock).toHaveBeenCalledTimes(1);
  const [url, init] = fetchMock.mock.calls[0];
  expect(url).toMatch(/\/hooks\/review\/arm$/);
  expect(init?.method).toBe('POST');
  expect(JSON.parse(String(init?.body))).toEqual({ content_hash: 'shown-hash' });
});

it('distinguishes clearing model overrides from leaving them unchanged', async () => {
  const fetchMock = reply({ success: true });
  await updateModel('model', { context_window: null, preferred_provider: null });
  await updateModel('model', { label: 'New label' });
  expect(fetchMock.mock.calls.map(([, init]) => JSON.parse(String(init?.body)))).toEqual([
    { context_window: null, preferred_provider: null },
    { label: 'New label' },
  ]);
});

it('mints for the new device’s origin, or requests a bare code without an origin', async () => {
  const fetchMock = reply({ code: 'example' });
  await mintPairingCode('https://reachable.example');
  await mintPairingCode(null);
  const origins = fetchMock.mock.calls.map(([url]) =>
    new URL(String(url), 'https://current.example').searchParams.get('origin'));
  expect(origins).toEqual(['https://reachable.example', null]);
});

it('rejects a preference refusal delivered with HTTP success as a verdict, not a transport error', async () => {
  const fetchMock = reply({ success: false, error: 'Unknown timezone' });
  const write = setPreference('timezone', 'unknown');
  await expect(write).rejects.toThrow('Unknown timezone');
  await expect(write.catch(isTransientFetchError)).resolves.toBe(false);
  expect(fetchMock).toHaveBeenCalledTimes(1);
});

it('does not acknowledge or retry a composing-thread mode conflict', async () => {
  const fetchMock = reply({ error: 'Mode conflict' }, 409);
  await expect(ensureThreadStarted('draft', 'lucidos')).rejects.toMatchObject({
    httpCode: 409, reason: 'Mode conflict',
  });
  expect(fetchMock).toHaveBeenCalledTimes(1);
});

it('bounds thread creation and reads a compose report when the engine returns one', async () => {
  const deadline = vi.spyOn(AbortSignal, 'timeout');
  const fetchMock = reply({});
  fetchMock.mockResolvedValueOnce(Response.json({ summary_version: 12, compose_epoch: 7, text: 'draft' }));
  await expect(ensureThreadStarted('draft', 'lucidos')).resolves.toMatchObject({ epoch: 7, revision: 12, text: 'draft' });
  await expect(ensureThreadStarted('draft', 'lucidos')).resolves.toBeNull();
  expect(deadline).toHaveBeenCalledTimes(2);
});

it('defaults legacy stop acknowledgements to canceled but preserves an explicit false', async () => {
  const fetchMock = reply({ canceled: false });
  fetchMock.mockResolvedValueOnce(new Response(null));
  fetchMock.mockResolvedValueOnce(new Response('not json'));
  await expect(stopClaudeCode()).resolves.toBe(true);
  await expect(stopClaudeCode()).resolves.toBe(true);
  await expect(stopClaudeCode()).resolves.toBe(false);
});

it('allows time for hardening and conflict work on both Apply routes', async () => {
  const deadline = vi.spyOn(AbortSignal, 'timeout');
  reply({});
  await applyChange('change');
  await applyAllChanges();
  expect(deadline).toHaveBeenCalledTimes(2);
  for (const [ms] of deadline.mock.calls) expect(ms).toBeGreaterThan(10_000);
});

it('gives every credential form read longer than the ordinary request deadline', async () => {
  const deadline = vi.spyOn(AbortSignal, 'timeout');
  const fetchMock = reply({});
  fetchMock.mockResolvedValueOnce(Response.json({ token: 'example' }));
  await getCredentialValue('credential');
  await getEmailAccount('mail');
  expect(deadline).toHaveBeenCalledTimes(3);
  for (const [ms] of deadline.mock.calls) expect(ms).toBeGreaterThan(10_000);
});

it('lets the engine finish OAuth refresh and SMTP send before the client deadline', async () => {
  const deadline = vi.spyOn(AbortSignal, 'timeout');
  reply({ success: true });
  await sendEmailConfirmed({ account: 'mail', to: ['reader@example.org'], subject: 'Test', body: 'Test' });
  expect(deadline).toHaveBeenCalledTimes(1);
  expect(deadline.mock.calls[0][0]).toBeGreaterThan(110_000);
});

it('does not present an empty install inventory when an older gateway returns the picker shell', async () => {
  const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(new Response('<!doctype html>', {
    headers: { 'Content-Type': 'text/html' },
  }));
  vi.stubGlobal('fetch', fetchMock);
  await expect(fetchInstallInventory()).rejects.toThrow();
  expect(fetchMock.mock.calls[0][0]).toMatch(/\/installs$/);
});
