import { noteCrashWorker } from '../utils/crashWorker';
import { postClientLog } from '../utils/clientLog';
import { withHomeBase, HOME_SCOPE_PATH } from '../utils/basePath';
import { isDevServerBundle, DEV_SERVER_SW_REASON } from '../utils/devServerBundle';
import { startPageHeartbeat } from '../utils/heartbeat';
import { reportStartupKind, startLivenessTracking } from '../utils/liveness';
import { isTauri } from '../utils/platform';
import { createSwFetchPathProbe } from '../utils/swFetchPathProbe';
import { createSwLivenessProbe } from '../utils/swLivenessProbe';
import { workspaceServiceWorkerUrl } from '../utils/workspaceServiceWorker';
import { requestServiceWorkerBuildId } from '../hooks/sw-update';
import { startAppUpdateProgress, stopAppUpdateProgress } from './actions/appUpdateProgressEvents';
import { syncClientUpdateFromBuild } from './actions/client-update';
import {
  addressHash, addressIsLanding, addressOpensSomething, handleHashLocation, setupHashDeeplinkRouting, takeAddress,
} from './actions/hash-deeplink-router';
import { dispatchDeepLink } from './actions/in-app-notification-toast';
import { deepLinkHash, hasDeepLinkParams, parseDeepLinkFromSwMessage } from './actions/notification-deeplink';
import { recoverServiceWorker, refreshPushSubscription, unregisterServiceWorker } from './actions/push';
import { startWorkspace } from './enterWorkspace';
import { homeIsSettled, inHomeWorkspace } from './openInWorkspace';
import { pendingPersistedPanelDrain, waitToRestorePanelsUntil } from './persistedPanelRestore';
import { watchResume } from './resumeWatch';
import { serviceWorkerBuildId, showToast, threadsLoaded } from './store';
import { pageFetch, pageInterval, pageTimeout, pageWait } from './workspaceRun';

const SW_PROBE_INTERVAL_MS = 5 * 60 * 1000;
const FIRST_SW_HEALTH_CHECK_MS = 5000;

function visibleOnlyInterval(tick: () => void, everyMs: number): () => void {
  let id: ReturnType<typeof pageInterval> | null = null;
  const stop = () => {
    if (id !== null) clearInterval(id);
    id = null;
  };
  const follow = () => {
    if (document.visibilityState === 'visible') id ??= pageInterval(tick, everyMs);
    else stop();
  };
  document.addEventListener('visibilitychange', follow);
  follow();
  return () => {
    document.removeEventListener('visibilitychange', follow);
    stop();
  };
}

function routeAddress(): void {
  if (homeIsSettled() || addressIsLanding() || !addressOpensSomething()) {
    handleHashLocation();
    return;
  }
  const hash = addressHash();
  const putBack = takeAddress();
  inHomeWorkspace({
    hash,
    act: () => {
      putBack();
      handleHashLocation();
    },
  });
}

function startNativeTaps(): () => void {
  let stopped = false;
  let stopNativeTap: (() => void) | null = null;
  const tapSetup = pageWait(import('./actions/thread-sync'))
    .then(({ setupNativePushTapRouting }) => setupNativePushTapRouting(inHomeWorkspace));
  waitToRestorePanelsUntil(tapSetup.then(() => pendingPersistedPanelDrain() ?? undefined).catch(() => undefined));
  tapSetup
    .then((un) => {
      if (stopped) un();
      else stopNativeTap = un;
    })
    .catch(() => {  });
  return () => {
    stopped = true;
    stopNativeTap?.();
  };
}

function startServiceWorker(): () => void {
  let stopped = false;
  let updateFoundReg: ServiceWorkerRegistration | null = null;

  const swLiveness = createSwLivenessProbe({
    ping: () => {
      const controller = navigator.serviceWorker?.controller;
      if (!controller) return false;
      controller.postMessage({ type: 'lucidos:ping' });
      return true;
    },
    onState: noteCrashWorker,
    recover: recoverServiceWorker,
    onRecovered: () => showToast('Notifications repaired: the service worker was unresponsive', 'info'),
  });
  const swFetchPath = createSwFetchPathProbe({
    hasController: () => !!navigator.serviceWorker?.controller,
    fetchUrl: (url, signal) => pageFetch(url, { signal, cache: 'no-store' }),
    healthUrl: withHomeBase('/api/v1/health'),
    recover: async () => {
      await unregisterServiceWorker();
      window.location.reload();
    },
    onSuspected: () => postClientLog('sw', 'fetch_path_slow', {}),
    onWedged: () => postClientLog('sw', 'fetch_path_wedged', {}),
  });

  function onUpdateFound(this: ServiceWorkerRegistration) {
    noteCrashWorker(5);
    const newWorker = this.installing;
    if (!newWorker) return;
    newWorker.addEventListener('statechange', () => {
      if (newWorker.state === 'activated') void syncClientUpdateFromBuild();
    });
  }

  function onControllerChange() {
    noteCrashWorker(3);
    requestServiceWorkerBuildId();
  }

  function onServiceWorkerMessage(event: MessageEvent) {
    const data = event.data as { type?: unknown; target?: unknown; buildId?: unknown; instance?: unknown } | null;
    if (!data || typeof data !== 'object') return;
    if (data.type === 'lucidos:deep-link') {
      const target = parseDeepLinkFromSwMessage(data.target);
      if (!target || !hasDeepLinkParams(target)) return;
      inHomeWorkspace({ hash: deepLinkHash(target), act: () => { dispatchDeepLink(target, 'os-notification'); } });
      return;
    }
    if (data.type === 'lucidos:pong') {
      swLiveness.notePong(data.instance);
      return;
    }
    if (data.type === 'lucidos:build-id') {
      if (typeof data.buildId === 'string') {
        serviceWorkerBuildId.value = data.buildId;
        void syncClientUpdateFromBuild();
      }
      return;
    }
  }

  if (!window.isSecureContext && !isTauri()) {
    console.warn(
      `[Startup] Insecure origin (${location.origin}): service worker + push notifications unavailable. Open Lucidos over https:// or localhost (SSH tunnel / tailscale serve).`,
    );
  }
  if (isDevServerBundle()) {
    console.warn(`[Startup] ${DEV_SERVER_SW_REASON}`);
  } else if ('serviceWorker' in navigator) {
    navigator.serviceWorker.register(workspaceServiceWorkerUrl(), { scope: HOME_SCOPE_PATH, updateViaCache: 'none' })
      .then(async () => {
        await refreshPushSubscription(await navigator.serviceWorker.ready);
      })
      .catch(() => showToast('Service worker registration failed. Push notifications may not work.', 'error'));

    navigator.serviceWorker.ready.then(reg => {
      if (stopped) return;
      updateFoundReg = reg;
      reg.addEventListener('updatefound', onUpdateFound);
    }).catch(() => {  });

    navigator.serviceWorker.addEventListener('message', onServiceWorkerMessage);

    requestServiceWorkerBuildId();
    navigator.serviceWorker.addEventListener('controllerchange', onControllerChange);
  }

  if (!isDevServerBundle()) void syncClientUpdateFromBuild();

  let swHealthRun: Promise<void> | null = null;
  const runSwHealth = (steps: () => Promise<void>) => (swHealthRun ??= (async () => {
    try {
      await steps();
    } finally {
      swHealthRun = null;
    }
  })());
  const checkSwHealth = () => runSwHealth(async () => {
    await swLiveness.check();
    await swFetchPath.check();
  });
  const bootFetchPathCheck = runSwHealth(() => swFetchPath.check())
    .catch(() => {  });
  const initialHealthCheck = pageTimeout(() => {
    bootFetchPathCheck
      .then(checkSwHealth)
      .catch(() => {  });
  }, FIRST_SW_HEALTH_CHECK_MS);

  function onResume() {
    if (!threadsLoaded.value) return;
    void syncClientUpdateFromBuild().then(async stale => {
      if (!stale) return;
      const reg = await navigator.serviceWorker?.getRegistration();
      if (reg) {
        noteCrashWorker(4);
        await reg.update();
      }
    }).catch(() => {});
    checkSwHealth().catch(() => {  });
  }
  const stopResume = watchResume(onResume);
  const stopSwProbe = visibleOnlyInterval(() => {
    checkSwHealth().catch(() => {  });
  }, SW_PROBE_INTERVAL_MS);

  return () => {
    stopped = true;
    swLiveness.stop();
    swFetchPath.stop();
    clearTimeout(initialHealthCheck);
    stopResume();
    stopSwProbe();
    navigator.serviceWorker?.removeEventListener('message', onServiceWorkerMessage);
    navigator.serviceWorker?.removeEventListener('controllerchange', onControllerChange);
    updateFoundReg?.removeEventListener('updatefound', onUpdateFound);
  };
}

export function startPage(): () => void {
  startAppUpdateProgress();
  reportStartupKind();
  const stopLiveness = startLivenessTracking();
  const stopNativeTaps = isTauri() ? startNativeTaps() : null;
  let stopHashRouting: (() => void) | null = null;
  const stopWorkspace = startWorkspace(() => { stopHashRouting = setupHashDeeplinkRouting(routeAddress); });
  const stopServiceWorker = startServiceWorker();
  const stopHeartbeat = isTauri() ? startPageHeartbeat() : null;
  return () => {
    stopWorkspace();
    stopHashRouting?.();
    stopServiceWorker();
    stopNativeTaps?.();
    stopLiveness();
    stopHeartbeat?.();
    stopAppUpdateProgress();
  };
}
