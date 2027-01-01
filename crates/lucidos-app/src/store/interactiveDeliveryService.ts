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
let service: InteractiveDeliveryService | null = null;
let failed: (error: unknown, retry: () => void, owner: symbol) => void = (error) => { throw error; };
let recovered: (owner: symbol) => void = () => {};

export function installInteractiveDeliveryService(
  next: InteractiveDeliveryService,
  onFailure: typeof failed,
  onRecovered: typeof recovered = () => {},
): () => void {
  service = next;
  failed = onFailure;
  recovered = onRecovered;
  return () => {
    if (service === next) {
      service = null;
      recovered = () => {};
    }
  };
}

function perform(action: (current: InteractiveDeliveryService) => Promise<void>): void {
  const owner = Symbol('interactive-delivery-action');
  const runAttempt = (retriedAbort: boolean): Promise<void> | void => {
    const retry = () => runAttempt(false);
    if (!service) {
      failed(new Error('Interactive delivery is not ready. Reopen Lucidos and retry.'), retry, owner);
      return;
    }
    const current = service;
    return action(current).then(
      () => recovered(owner),
      (error) => {
        if (!retriedAbort && isAbortError(error) && service === current) {
          return runAttempt(true);
        }
        if (rerunWhenPageShows(error, retry)) return;
        failed(error, retry, owner);
        void current.reconsider().catch(() => {});
      },
    );
  };
  runAttempt(false);
}

export function submitInteractiveRequest(request: Omit<InteractiveRequest, 'id'>, id: string | undefined): void {
  if (!id) {
    failed(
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
  if (!service) throw new Error('Interactive delivery is not ready. Reopen Lucidos and retry.');
  const current = service;
  const run = () => current.reconcileForms(keys(known), keys(open), keys(resolved));
  try {
    try { await run(); }
    catch (error) {
      if (!isAbortError(error) || service !== current) throw error;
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
  if (!service) throw new Error('Interactive delivery is not ready. Reopen Lucidos and retry.');
  return service.formIds();
}

export async function synchronizeInteractiveForms(body: () => Promise<void>): Promise<void> {
  if (!service) throw new Error('Interactive delivery is not ready. Reopen Lucidos and retry.');
  await service.synchronizeForms(body);
}
