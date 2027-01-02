import { workspaceState } from './workspaceState';
import type { InteractiveRequest } from './interactiveDeliveryRecords';
import { DeviceDatabaseReleasedError, rerunWhenPageShows } from './deviceDatabase';
import { isAbortError } from '../utils/errorDetail';

export interface InteractiveDeliveryService {
  formIds(): Promise<string[]>;
  synchronizeForms(body: () => Promise<void>): Promise<void>;
  reconcileForms(known: string[], open: string[], resolved: string[]): Promise<void>;
  submit(request: InteractiveRequest): Promise<void>;
  resolve(id: string): Promise<void>;
  publish(): Promise<void>;
  reconsider(): Promise<void>;
}
const service = workspaceState<InteractiveDeliveryService | null>(() => null);
const failed = workspaceState<(error: unknown, retry: () => void, owner: symbol) => void>(() => (error) => { throw error; });
const recovered = workspaceState<(owner: symbol) => void>(() => () => {});

export function installInteractiveDeliveryService(
  next: InteractiveDeliveryService,
  onFailure: typeof failed.current,
  onRecovered: typeof recovered.current = () => {},
): () => void {
  service.current = next;
  failed.current = onFailure;
  recovered.current = onRecovered;
  return () => {
    if (service.current === next) {
      service.current = null;
      recovered.current = () => {};
    }
  };
}

function perform(action: (current: InteractiveDeliveryService) => Promise<void>): void {
  const owner = Symbol('interactive-delivery-action');
  const runAttempt = (retriedAbort: boolean): Promise<void> | void => {
    const retry = () => runAttempt(false);
    if (!service.current) {
      failed.current(new Error('Interactive delivery is not ready. Reopen Lucidos and retry.'), retry, owner);
      return;
    }
    const current = service.current;
    return action(current).then(
      () => recovered.current(owner),
      (error) => {
        if (!retriedAbort && isAbortError(error) && service.current === current) {
          return runAttempt(true);
        }
        if (rerunWhenPageShows(error, retry)) return;
        failed.current(error, retry, owner);
        void current.reconsider().catch(() => {});
      },
    );
  };
  runAttempt(false);
}

export function submitInteractiveRequest(request: Omit<InteractiveRequest, 'id'>, id: string | undefined): void {
  if (!id) {
    failed.current(
      new Error('The interactive request has no event identity. Reconnect Lucidos and retry from its thread.'),
      () => location.reload(),
      Symbol('interactive-delivery-missing-id'),
    );
    return;
  }
  perform((current) => current.submit({ ...request, id }));
}
export function resolveInteractiveForm(id: string): void {
  perform((current) => current.resolve(`form:${id}`));
}

export async function reconcileInteractiveForms(known: string[], open: string[], resolved: string[]): Promise<void> {
  if (!known.length) return;
  const keys = (ids: string[]) => ids.map((id) => `form:${id}`);
  if (!service.current) throw new Error('Interactive delivery is not ready. Reopen Lucidos and retry.');
  const current = service.current;
  const run = () => current.reconcileForms(keys(known), keys(open), keys(resolved));
  try {
    try { await run(); }
    catch (error) {
      if (!isAbortError(error) || service.current !== current) throw error;
      await run();
    }
  } catch (error) {
    if (!(error instanceof DeviceDatabaseReleasedError)) {
      await current.reconsider().catch(() => {});
    }
    throw error;
  }
}

export async function snapshotInteractiveForms(): Promise<string[]> {
  if (!service.current) throw new Error('Interactive delivery is not ready. Reopen Lucidos and retry.');
  return service.current.formIds();
}

export async function synchronizeInteractiveForms(body: () => Promise<void>): Promise<void> {
  if (!service.current) throw new Error('Interactive delivery is not ready. Reopen Lucidos and retry.');
  await service.current.synchronizeForms(body);
}
