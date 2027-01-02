import { effect } from '@preact/signals';
import { activeInlineForm, confirmState, ensureAskDialogsReady, removeToast, showConfirm, showToast } from '../store';
import { installInteractiveDeliveryService } from '../interactiveDeliveryService';
import { clearInteractiveDeliveryError, showInteractiveDeliveryError } from '../interactiveDeliveryError';
import { rerunWhenPageShows } from '../deviceDatabase';
import type { InteractiveRequest } from '../interactiveDeliveryRecords';
import type { FormRequestEvent } from '../thread-events/thread-event-types';
import { presentFormRequest } from './form-requests';
import { presentThreadNavigation, type handleNavigationRequest } from './navigation-request';
import { presentOAuthAccountConnected } from './oauth';
import { getDeviceId } from './devices';
import { setDevicePushEnabled } from './push';
import { homeWorkspaceIsBound } from '../../utils/basePath';
import { errorDetail, isAbortError } from '../../utils/errorDetail';
import { lazyModule } from '../../utils/lazyComponent';

const deviceAdapter = lazyModule(() => import('../interactiveDeliveryDevice'));
type DeviceCoordinator = ReturnType<typeof import('../interactiveDeliveryDevice')['createDeviceInteractiveDelivery']>;

export function presentInteractiveRequest(request: InteractiveRequest): boolean {
  const payload = request.payload;
  switch (request.kind) {
    case 'form':
      return presentFormRequest(payload.threadId as string, payload.event as FormRequestEvent);
    case 'navigation':
      presentThreadNavigation(payload.nav as Parameters<typeof handleNavigationRequest>[0], payload.sourceThreadId as string);
      return true;
    case 'oauth-connected':
      presentOAuthAccountConnected(payload);
      return true;
    case 'push-enable':
      if (!homeWorkspaceIsBound() || confirmState.peek().visible) return false;
      void showConfirm('Enable push notifications?', 'Enable', { variant: 'default' })
        .then(async (ok) => { if (ok) await setDevicePushEnabled(getDeviceId(), true); })
        .catch((error) => showToast(`Failed to enable push notifications: ${errorDetail(error)}`, 'error'));
      return true;
  }
}

export function installInteractiveDelivery(register = installInteractiveDeliveryService): () => void {
  let stopped = false;
  const backgroundError = Symbol('interactive-delivery-background');
  const failed = (error: unknown, retry: () => void, owner: symbol = backgroundError) => {
    if (stopped) return;
    if (rerunWhenPageShows(error, () => { if (!stopped) retry(); })) return;
    showInteractiveDeliveryError(error, retry, owner);
  };
  const recovered = (owner: symbol = backgroundError) => {
    clearInteractiveDeliveryError(owner);
  };
  const deviceId = getDeviceId();
  let ready: Promise<DeviceCoordinator> | null = null;
  async function initialize(): Promise<DeviceCoordinator> {
    if (!await deviceAdapter.preload()) throw new Error('Delivery code could not load. Retry or refresh Lucidos.');
    return deviceAdapter.get().createDeviceInteractiveDelivery({
      deviceId,
      ready: ensureAskDialogsReady,
      present: presentInteractiveRequest,
      uncertain: (request) => {
        const toastKey = `interactive-uncertain-${request.id}`;
        const owner = Symbol(toastKey);
        const retryUncertain = (): Promise<void> => {
          return coordinator.retry(request.id).then(
            () => {
              removeToast(toastKey);
              recovered(owner);
            },
            (error) => failed(error, retryUncertain, owner),
          );
        };
        showToast('An interactive request may already have opened. Retry only if you still need it.', 'warning', {
          key: toastKey,
          action: { label: 'Retry', onClick: retryUncertain },
        });
      },
      failed: (error) => failed(error, reconsider, backgroundError),
      recovered: () => recovered(backgroundError),
    });
  }
  function assertRunning(): void {
    if (stopped) throw new Error('Interactive delivery stopped. Reopen Lucidos.');
  }
  async function run<T>(action: (current: DeviceCoordinator) => Promise<T>): Promise<T> {
    assertRunning();
    const current = await (ready ??= initialize().catch((error) => { ready = null; throw error; }));
    assertRunning();
    return action(current);
  }
  const coordinator = {
    formIds: () => run((current) => current.formIds()),
    synchronizeForms: (body: () => Promise<void>) => run((current) => current.synchronizeForms(body)),
    reconcileForms: (known: string[], open: string[], resolved: string[]) => run((current) => current.reconcileForms(known, open, resolved)),
    submit: (request: InteractiveRequest) => run((current) => current.submit(request)),
    resolve: (id: string) => run((current) => current.resolve(id)),
    publish: () => run((current) => current.publish()),
    reconsider: () => run((current) => current.reconsider()),
    retry: (id: string) => run((current) => current.retry(id)),
  };
  function reconsider(): Promise<void> {
    const attempt = (retriedAbort: boolean): Promise<void> => {
      return coordinator.reconsider().then(
        () => recovered(backgroundError),
        (error) => {
          if (!retriedAbort && isAbortError(error)) {
            return attempt(true);
          }
          failed(error, reconsider, backgroundError);
        },
      );
    };
    return attempt(false);
  }
  const uninstall = register(coordinator, failed, recovered);
  const stopBusy = effect(() => {
    void activeInlineForm.value;
    void confirmState.value;
    void coordinator.publish().then(
      () => recovered(backgroundError),
      (error) => {
        if (stopped) return;
        if (rerunWhenPageShows(error, () => { if (!stopped) reconsider(); })) return;
        if (isAbortError(error)) {
          // BEST-EFFORT: browser-aborted IndexedDB transaction or Web Lock during
          // busy-state publish; recovery reconsider runs immediately and the next
          // interaction or event retries.
          console.warn('[InteractiveDelivery] busy-state publish aborted; recovering', error);
          void coordinator.reconsider().then(
            () => recovered(backgroundError),
            (recoveryError) => {
              if (stopped || isAbortError(recoveryError)) return;
              failed(recoveryError, reconsider, backgroundError);
            },
          );
          return;
        }
        failed(error, reconsider, backgroundError);
        void coordinator.reconsider().catch((recoveryError) => {
          if (stopped || isAbortError(recoveryError)) return;
          failed(recoveryError, reconsider, backgroundError);
        });
      },
    );
  });
  return () => {
    stopped = true;
    stopBusy();
    uninstall();
    void ready?.then((current) => current.stop().catch((error) => {
      showToast(`Interactive delivery cleanup failed: ${errorDetail(error)}`, 'error');
    })).catch((error) => failed(error, reconsider, backgroundError));
  };
}
