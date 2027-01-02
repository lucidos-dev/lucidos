import { combineAbortSignals } from '../utils/abortSignals';

type RunResource = { readonly readyState?: number } & (
  { close(): void } | { abort(): void; readonly DONE?: number }
);

const CLOSING_OR_CLOSED = 2;

let run = new AbortController();
const openResources = new Set<RunResource>();

function finished(resource: RunResource): boolean {
  const done = 'close' in resource ? CLOSING_OR_CLOSED : resource.DONE;
  const { readyState } = resource;
  return done !== undefined && readyState !== undefined && readyState >= done;
}

function stop(resource: RunResource): void {
  if (finished(resource)) return;
  if ('close' in resource) resource.close();
  else resource.abort();
}

export function runSignal(): AbortSignal {
  return run.signal;
}

export function endRun(): void {
  run.abort(new DOMException('The page left this workspace', 'AbortError'));
  for (const resource of openResources) stop(resource);
  openResources.clear();
}

export function startRun(): void {
  if (!run.signal.aborted) throw new Error('The previous workspace run has not ended');
  run = new AbortController();
}

export function inRun<T>(work: PromiseLike<T>): Promise<T> {
  return whileAlive(run.signal, work);
}

function whileAlive<T>(signal: AbortSignal, work: PromiseLike<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    work.then(
      (value) => { if (!signal.aborted) resolve(value); },
      (error: unknown) => { if (!signal.aborted) reject(error); },
    );
  });
}

export function pageWait<T>(work: Promise<T>): Promise<T> {
  return work;
}

export function whileRun<A extends unknown[]>(listener: (...args: A) => void): (...args: A) => void {
  const { signal } = run;
  return (...args) => { if (!signal.aborted) listener(...args); };
}

const BODY_READS = ['arrayBuffer', 'blob', 'formData', 'json', 'text'] as const;

export function bodyInRun(response: Response, signal = run.signal): Response {
  for (const name of BODY_READS) {
    const read = response[name] as (() => Promise<unknown>) | undefined;
    if (typeof read !== 'function') continue;
    Object.defineProperty(response, name, {
      configurable: true,
      value: () => whileAlive(signal, signal.aborted ? Promise.resolve() : read.call(response)),
    });
  }
  const copy = response.clone as Response['clone'] | undefined;
  if (typeof copy === 'function') {
    Object.defineProperty(response, 'clone', { configurable: true, value: () => bodyInRun(copy.call(response), signal) });
  }
  return response;
}

export function runFetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
  const { signal } = run;
  const response = init === undefined ? fetch(input) : fetch(input, init);
  return whileAlive(signal, response).then((value) => bodyInRun(value, signal));
}

export function pageFetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
  return fetch(input, init);
}

export function onRunEnd(listener: () => void): () => void {
  const { signal } = run;
  if (signal.aborted) listener();
  else signal.addEventListener('abort', listener, { once: true });
  return () => signal.removeEventListener('abort', listener);
}

export function runTimeout(callback: () => void, ms?: number): ReturnType<typeof setTimeout> {
  return setTimeout(whileRun(callback), ms);
}

export function runInterval(callback: () => void, ms?: number): ReturnType<typeof setInterval> {
  const { signal } = run;
  const id = setInterval(() => {
    if (signal.aborted) clearInterval(id);
    else callback();
  }, ms);
  return id;
}

export function pageTimeout(callback: () => void, ms?: number): ReturnType<typeof setTimeout> {
  return setTimeout(callback, ms);
}

export function pageInterval(callback: () => void, ms?: number): ReturnType<typeof setInterval> {
  return setInterval(callback, ms);
}

export function closeWithRun<T extends RunResource>(resource: T): T {
  for (const open of openResources) {
    if (finished(open)) openResources.delete(open);
  }
  if (run.signal.aborted) stop(resource);
  else openResources.add(resource);
  return resource;
}

type LockBody<T> = (lock: Lock | null) => Promise<T> | T;

export function runLock<T>(name: string, options: LockOptions, body: LockBody<T>): Promise<T> {
  const { signal } = run;
  const takesSignal = !options.ifAvailable && !options.steal;
  const requested = takesSignal
    ? { ...options, signal: options.signal ? combineAbortSignals(options.signal, signal) : signal }
    : options;
  const answer = navigator.locks.request(name, requested, (lock) => new Promise<T>((resolve, reject) => {
    const release = () => resolve(undefined as T);
    if (signal.aborted) {
      release();
      return;
    }
    signal.addEventListener('abort', release, { once: true });
    new Promise<T>((settle) => settle(body(lock))).then(resolve, reject)
      .finally(() => signal.removeEventListener('abort', release));
  }));
  return inRun(answer as Promise<T>);
}

export function pageLock<T>(name: string, options: LockOptions, body: LockBody<T>): Promise<T> {
  return navigator.locks.request(name, options, body) as Promise<T>;
}
