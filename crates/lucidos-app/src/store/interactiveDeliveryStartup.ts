import { installInteractiveDeliveryService, type InteractiveDeliveryService } from './interactiveDeliveryService';
import { clearInteractiveDeliveryError, showInteractiveDeliveryError } from './interactiveDeliveryError';
import { rerunWhenPageShows } from './deviceDatabase';
import { prefetchWhenIdle } from '../utils/idlePrefetch';
import { lazyModule } from '../utils/lazyComponent';

const dispatcher = lazyModule(() => import('./actions/interactive-delivery'));

export function installDeferredInteractiveDelivery(): () => void {
  let stopped = false;
  let loading: Promise<void> | null = null;
  let stopDispatcher: (() => void) | undefined;
  let accept!: (service: InteractiveDeliveryService) => void;
  let cancel!: (error: Error) => void;
  const ready = new Promise<InteractiveDeliveryService>((resolve, reject) => { accept = resolve; cancel = reject; });
  void ready.catch(() => {});
  const startupError = Symbol('interactive-delivery-startup');
  const failed = (error: unknown, retry: () => void, owner: symbol = startupError) => {
    if (stopped) return;
    if (rerunWhenPageShows(error, () => { if (!stopped) retry(); })) return;
    showInteractiveDeliveryError(error, retry, owner);
  };
  const recovered = (owner: symbol = startupError) => {
    clearInteractiveDeliveryError(owner);
  };
  async function run<T>(action: (service: InteractiveDeliveryService) => Promise<T>): Promise<T> {
    const service = await ready;
    if (stopped) throw new Error('Interactive delivery stopped. Reopen Lucidos.');
    return action(service);
  }
  const uninstall = installInteractiveDeliveryService({
    formIds: () => run((service) => service.formIds()),
    synchronizeForms: (body) => run((service) => service.synchronizeForms(body)),
    reconcileForms: (known, open, resolved) => run((service) => service.reconcileForms(known, open, resolved)),
    submit: (request) => run((service) => service.submit(request)),
    resolve: (id) => run((service) => service.resolve(id)),
    publish: () => run((service) => service.publish()),
    reconsider: () => run((service) => service.reconsider()),
  }, failed, recovered);
  function retry(): Promise<void> { return start(true); }
  function start(onDemand: boolean): Promise<void> {
    if (stopped || stopDispatcher) return Promise.resolve();
    return loading ??= initialize(onDemand).catch((error) => failed(error, retry, startupError)).finally(() => { loading = null; });
  }
  async function initialize(onDemand: boolean): Promise<void> {
    const loaded = onDemand ? await dispatcher.preload() : await dispatcher.prefetch();
    if (!loaded) throw new Error('Delivery code could not load. Retry or refresh Lucidos.');
    if (stopped) return;
    stopDispatcher = dispatcher.get().installInteractiveDelivery((service) => {
      accept(service);
      return () => {};
    });
    recovered(startupError);
  }
  prefetchWhenIdle({ preload: () => start(false) });
  return () => {
    stopped = true;
    uninstall();
    cancel(new Error('Interactive delivery stopped. Reopen Lucidos.'));
    stopDispatcher?.();
  };
}
