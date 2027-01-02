import { closeWithRun, inRun, onRunEnd, runLock, whileRun } from './workspaceRun';
import { isTauri } from '../utils/platform';
import { WORKSPACE_ID } from '../utils/basePath';
import { isAbortError } from '../utils/errorDetail';
import { deviceDatabaseName, rerunWhenPageShows } from './deviceDatabase';
import { createInteractiveDelivery, type InteractiveDeliveryDependencies } from './interactiveDelivery';
import { createInteractiveDeliveryBackend } from './interactiveDeliveryRecords';
import { holdPageOwnerLock, liveOwnerIds, pageOwnerId, PAGE_OWNER_LOCK_PREFIX } from './pageOwner';
import { assertNativeWindowShownReady, currentWindowView, observeWindowState, waitForNativeWindowShown } from './windowPeers';

export function interactiveDeliveryName(workspaceId: string | null, deviceId: string): string {
  return `${deviceDatabaseName('lucidos-interactive-delivery', workspaceId)}:device:${deviceId}`;
}

export function createDeviceInteractiveDelivery(options: {
  deviceId: string;
  ready?(): Promise<void>;
  present: InteractiveDeliveryDependencies['present'];
  uncertain: InteractiveDeliveryDependencies['uncertain'];
  failed(error: unknown): void;
  recovered?(): void;
}) {
  const name = interactiveDeliveryName(WORKSPACE_ID, options.deviceId);
  const lifetime = new AbortController();
  const watched = new Set<string>();
  const backend = createInteractiveDeliveryBackend(name);
  let channel: BroadcastChannel | null = null;
  try { if (typeof BroadcastChannel !== 'undefined') channel = closeWithRun(new BroadcastChannel(name)); }
  catch {  }
  holdPageOwnerLock();

  function deferIfPageHid(error: unknown): boolean {
    return rerunWhenPageShows(error, () => {
      if (!lifetime.signal.aborted) {
        void coordinator.reconsider().then(() => options.recovered?.(), report);
      }
    });
  }

  function report(error: unknown): void {
    if (lifetime.signal.aborted || deferIfPageHid(error)) return;
    if (isAbortError(error)) {
      // BEST-EFFORT: browser-aborted IndexedDB transaction or Web Lock during
      // background state sync or peer watch; recovery reconsider runs immediately
      // and the next interaction or event retries.
      console.warn('[InteractiveDelivery] background coordination aborted; recovering', error);
      void coordinator.reconsider().then(
        () => options.recovered?.(),
        (recoveryError) => {
          if (lifetime.signal.aborted || deferIfPageHid(recoveryError)) return;
          if (isAbortError(recoveryError)) {
            console.warn('[InteractiveDelivery] background recovery aborted', recoveryError);
            return;
          }
          options.failed(recoveryError);
        },
      );
      return;
    }
    options.failed(error);
    void coordinator.reconsider().catch((recoveryError) => {
      if (lifetime.signal.aborted || deferIfPageHid(recoveryError) || isAbortError(recoveryError)) return;
      options.failed(recoveryError);
    });
  }

  function watch(owner: string): void {
    if (owner === pageOwnerId || watched.has(owner)) return;
    watched.add(owner);
    void runLock(PAGE_OWNER_LOCK_PREFIX + owner, { signal: lifetime.signal }, () => {
      watched.delete(owner);
      if (!lifetime.signal.aborted) {
        void coordinator.reconsider().then(() => options.recovered?.(), report);
      }
    }).catch((error) => {
      watched.delete(owner);
      report(error);
    });
  }

  const coordinator = createInteractiveDelivery({
    ownerId: pageOwnerId,
    backend: {
      async update(change) {
        const journal = await inRun(backend.update(whileRun(change)));
        for (const owner of Object.keys(journal.participants)) watch(owner);
        return journal;
      },
    },
    exclusive: async (body) => {
      if (typeof indexedDB === 'undefined' || typeof navigator === 'undefined' || !navigator.locks || !channel) {
        throw new Error('Interactive requests need IndexedDB, Web Locks and BroadcastChannel. Reopen Lucidos in a supported browser with device storage enabled.');
      }
      if (options.ready) await inRun(options.ready());
      if (isTauri()) {
        await inRun(waitForNativeWindowShown());
        assertNativeWindowShownReady();
      }
      return runLock(name, { signal: lifetime.signal }, body);
    },
    liveOwners: liveOwnerIds,
    readSelf: () => {
      const view = currentWindowView();
      if (isTauri()) assertNativeWindowShownReady();
      return view;
    },
    present: options.present,
    uncertain: options.uncertain,
    changed: () => { if (!lifetime.signal.aborted) channel?.postMessage('changed'); },
    now: Date.now,
  });
  if (channel) channel.onmessage = whileRun(() => { void coordinator.reconsider().then(() => options.recovered?.(), report); });
  const stopObserving = observeWindowState(whileRun(() => { void coordinator.publish().then(() => options.recovered?.(), report); }));
  const disconnect = () => {
    stopObserving();
    lifetime.abort();
    channel?.close();
  };
  const unregisterEnd = onRunEnd(disconnect);

  return {
    ...coordinator,
    publish: () => coordinator.publish().then(() => { options.recovered?.(); }),
    async synchronizeForms(body: () => Promise<void>): Promise<void> {
      if (typeof navigator === 'undefined' || !navigator.locks) {
        throw new Error('Interactive forms need Web Locks. Reopen Lucidos in a supported browser.');
      }
      await runLock(`${name}:form-sync`, { signal: lifetime.signal }, body);
    },
    async stop() {
      unregisterEnd();
      if (lifetime.signal.aborted) return;
      stopObserving();
      try { await coordinator.stop(); }
      finally { disconnect(); }
    },
  };
}
