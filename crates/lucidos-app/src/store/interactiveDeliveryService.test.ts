import { expect, it, vi } from 'vitest';
import { DeviceDatabaseReleasedError } from './deviceDatabase';
import {
  installInteractiveDeliveryService,
  reconcileInteractiveForms,
  submitInteractiveRequest,
  type InteractiveDeliveryService,
} from './interactiveDeliveryService';

it('recovers a failed reconciliation claim before reporting the original error', async () => {
  const failure = new Error('Receipt write failed');
  let finishRecovery!: () => void;
  const recovery = new Promise<void>((resolve) => { finishRecovery = resolve; });
  const service: InteractiveDeliveryService = {
    formIds: vi.fn(async () => []),
    synchronizeForms: (body) => body(),
    reconcileForms: vi.fn().mockRejectedValue(failure),
    submit: vi.fn(), resolve: vi.fn(), publish: vi.fn(),
    reconsider: vi.fn(() => recovery),
  };
  const uninstall = installInteractiveDeliveryService(service, vi.fn());
  try {
    let settled = false;
    const result = reconcileInteractiveForms(['request'], [], []).catch((error) => {
      settled = true;
      return error;
    });
    await vi.waitFor(() => expect(service.reconsider).toHaveBeenCalledOnce());
    expect(settled).toBe(false);
    finishRecovery();
    expect(await result).toBe(failure);
    expect(service.reconcileForms).toHaveBeenCalledWith(['form:request'], [], []);

    vi.mocked(service.reconsider).mockRejectedValueOnce(new Error('Storage unavailable'));
    await expect(reconcileInteractiveForms(['request'], [], [])).rejects.toBe(failure);
  } finally { finishRecovery(); uninstall(); }
});

it('retries a transient AbortError once on submit before surfacing an error, and notifies recovery on retry', async () => {
  const service: InteractiveDeliveryService = {
    formIds: vi.fn(async () => []),
    synchronizeForms: (body) => body(),
    reconcileForms: vi.fn(async () => {}),
    submit: vi.fn(), resolve: vi.fn(async () => {}), publish: vi.fn(async () => {}),
    reconsider: vi.fn(async () => {}),
  };
  const onFailure = vi.fn();
  const onRecovered = vi.fn();
  const uninstall = installInteractiveDeliveryService(service, onFailure, onRecovered);
  try {
    vi.mocked(service.submit)
      .mockRejectedValueOnce(new DOMException('The write was aborted', 'AbortError'))
      .mockResolvedValueOnce(undefined);
    submitInteractiveRequest({ kind: 'navigation', payload: {}, preference: { threadId: 't' } }, 'ev-1');
    await vi.waitFor(() => expect(service.submit).toHaveBeenCalledTimes(2));
    expect(onFailure).not.toHaveBeenCalled();

    const persistentAbort = new DOMException('The write was aborted', 'AbortError');
    vi.mocked(service.submit)
      .mockRejectedValueOnce(persistentAbort)
      .mockRejectedValueOnce(persistentAbort)
      .mockResolvedValueOnce(undefined);
    submitInteractiveRequest({ kind: 'navigation', payload: {}, preference: { threadId: 't' } }, 'ev-2');
    await vi.waitFor(() => expect(onFailure).toHaveBeenCalledOnce());
    const [err, retry, owner] = onFailure.mock.calls[0]!;
    expect(err).toBe(persistentAbort);
    retry();
    await vi.waitFor(() => expect(onRecovered).toHaveBeenCalledWith(owner));
  } finally { uninstall(); }
});

it('defers submit silently to pageshow on DeviceDatabaseReleasedError', async () => {
  const service: InteractiveDeliveryService = {
    formIds: vi.fn(async () => []),
    synchronizeForms: (body) => body(),
    reconcileForms: vi.fn(async () => {}),
    submit: vi.fn()
      .mockRejectedValueOnce(new DeviceDatabaseReleasedError('lucidos-interactive-delivery'))
      .mockResolvedValueOnce(undefined),
    resolve: vi.fn(async () => {}), publish: vi.fn(async () => {}),
    reconsider: vi.fn(async () => {}),
  };
  const onFailure = vi.fn();
  const uninstall = installInteractiveDeliveryService(service, onFailure);
  try {
    submitInteractiveRequest({ kind: 'navigation', payload: {}, preference: { threadId: 't' } }, 'ev-hide');
    await vi.waitFor(() => expect(service.submit).toHaveBeenCalledTimes(1));
    expect(onFailure).not.toHaveBeenCalled();
    window.dispatchEvent(new Event('pageshow'));
    await vi.waitFor(() => expect(service.submit).toHaveBeenCalledTimes(2));
    expect(onFailure).not.toHaveBeenCalled();
  } finally { uninstall(); }
});

it('retries a transient AbortError once during reconcileInteractiveForms', async () => {
  const service: InteractiveDeliveryService = {
    formIds: vi.fn(async () => []),
    synchronizeForms: (body) => body(),
    reconcileForms: vi.fn()
      .mockRejectedValueOnce(new DOMException('The write was aborted', 'AbortError'))
      .mockResolvedValueOnce(undefined),
    submit: vi.fn(async () => {}), resolve: vi.fn(async () => {}), publish: vi.fn(async () => {}),
    reconsider: vi.fn(async () => {}),
  };
  const uninstall = installInteractiveDeliveryService(service, vi.fn());
  try {
    await reconcileInteractiveForms(['req'], ['req'], []);
    expect(service.reconcileForms).toHaveBeenCalledTimes(2);
  } finally { uninstall(); }
});

it('does not reopen IndexedDB via reconsider when reconcileInteractiveForms fails on pagehide release', async () => {
  const released = new DeviceDatabaseReleasedError('lucidos-interactive-delivery');
  const service: InteractiveDeliveryService = {
    formIds: vi.fn(async () => []),
    synchronizeForms: (body) => body(),
    reconcileForms: vi.fn().mockRejectedValueOnce(released),
    submit: vi.fn(async () => {}), resolve: vi.fn(async () => {}), publish: vi.fn(async () => {}),
    reconsider: vi.fn(async () => {}),
  };
  const uninstall = installInteractiveDeliveryService(service, vi.fn());
  try {
    await expect(reconcileInteractiveForms(['req'], ['req'], [])).rejects.toBe(released);
    expect(service.reconsider).not.toHaveBeenCalled();
  } finally { uninstall(); }
});
