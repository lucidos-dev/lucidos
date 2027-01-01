// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const fetchMock = vi.fn();
const listeners: Array<[string, EventListenerOrEventListenerObject]> = [];
const addEventListener = window.addEventListener.bind(window);

function setBase(href: string): void {
  document.head.querySelector('base')?.remove();
  const base = document.createElement('base');
  base.href = href;
  document.head.append(base);
}

async function bootThenLoadApp() {
  await import('../../../../packages/lucidos-sdk/src/boot/host.ts');
  const posted = (code: string) => themeModePosts().filter((body) => body.code === code).length;
  const postedBeforeApp = fetchMock.mock.calls.length;
  await import('./clientLog');
  const { pickerSession } = await import('../store/pickerSession');
  return { pickerSession, posted, postedBeforeApp };
}

function themeModePosts(): Array<{ category: string; code: string }> {
  return fetchMock.mock.calls
    .map(([, init]) => JSON.parse((init as RequestInit).body as string))
    .filter((body) => body.category === 'theme-mode');
}

function firePageshow(): void {
  window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: false }));
}

beforeEach(() => {
  vi.resetModules();
  fetchMock.mockReset().mockResolvedValue({});
  vi.stubGlobal('fetch', fetchMock);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.spyOn(window, 'addEventListener').mockImplementation((type, listener, options) => {
    listeners.push([type, listener]);
    addEventListener(type, listener, options);
  });
  window.__clientLogBootQueue = undefined;
  window.__clientLogBootSink = undefined;
});

afterEach(() => {
  for (const [type, listener] of listeners.splice(0)) window.removeEventListener(type, listener);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.head.querySelector('base')?.remove();
});

it('holds picker boot lines until pairing resolves, then posts each once', async () => {
  setBase('/~/');
  const { pickerSession, posted, postedBeforeApp } = await bootThenLoadApp();
  expect(postedBeforeApp).toBe(0);
  firePageshow();
  expect(fetchMock).not.toHaveBeenCalled();

  pickerSession.value = 'paired';
  expect(posted('fouc')).toBe(1);
  expect(posted('pageshow')).toBe(1);

  firePageshow();
  expect(posted('pageshow')).toBe(2);
  expect(posted('fouc')).toBe(1);
  expect(fetchMock.mock.calls.every(([url]) => url === '/~/api/v1/internal/client-log')).toBe(true);
});

it.each(['unpaired', 'unreachable'] as const)('never posts from a picker that resolves %s', async (state) => {
  setBase('/~/');
  const { pickerSession } = await bootThenLoadApp();
  const { postClientLog } = await import('./clientLog');
  postClientLog('lifecycle', 'startup', {});
  pickerSession.value = state;
  firePageshow();
  postClientLog('lifecycle', 'startup', {});
  expect(fetchMock).not.toHaveBeenCalled();
});

it('closes a paired picker logger once the gateway refuses it with 401', async () => {
  setBase('/~/');
  const { pickerSession } = await bootThenLoadApp();
  const { postClientLog } = await import('./clientLog');
  pickerSession.value = 'paired';
  fetchMock.mockClear().mockResolvedValue({ status: 401 });
  postClientLog('lifecycle', 'startup', {});
  await vi.waitFor(() => expect(pickerSession.value).toBe('unpaired'));
  postClientLog('lifecycle', 'startup', {});
  expect(fetchMock).toHaveBeenCalledTimes(1);
});

it('closes picker perf samples once the gateway refuses them with 401', async () => {
  setBase('/~/');
  const perf = await import('./perfQueue');
  const { pickerSession } = await import('../store/pickerSession');
  perf._setPerfEnabledForTesting(true);
  pickerSession.value = 'paired';
  fetchMock.mockResolvedValue({ status: 401 });
  perf.recordPerfSample('interaction', { durationMs: 1 });
  perf.flushPerfQueue();
  await vi.waitFor(() => expect(pickerSession.value).toBe('unpaired'));
  perf.recordPerfSample('interaction', { durationMs: 1 });
  perf.flushPerfQueue();
  expect(fetchMock).toHaveBeenCalledTimes(1);
  perf._resetPerfQueueForTesting();
});

it('posts from a workspace page at once, before the app loads', async () => {
  setBase('/myws/');
  const { postedBeforeApp } = await bootThenLoadApp();
  expect(postedBeforeApp).toBe(1);
  const { postClientLog } = await import('./clientLog');
  postClientLog('lifecycle', 'startup', {});
  expect(fetchMock).toHaveBeenCalledTimes(2);
  expect(window.__clientLogBootSink).toBeUndefined();
});

it.each([
  ['paired', 1],
  ['unpaired', 0],
] as const)('holds picker perf samples until pairing resolves %s', async (state, batches) => {
  setBase('/~/');
  const perf = await import('./perfQueue');
  const { pickerSession } = await import('../store/pickerSession');
  perf._setPerfEnabledForTesting(true);
  perf.recordPerfSample('interaction', { durationMs: 1 });
  perf.flushPerfQueue();
  expect(fetchMock).not.toHaveBeenCalled();
  pickerSession.value = state;
  perf.flushPerfQueue();
  perf.flushPerfQueue();
  expect(fetchMock).toHaveBeenCalledTimes(batches);
  if (batches) expect(fetchMock.mock.calls[0][0]).toBe('/~/api/v1/internal/client-logs');
  perf._resetPerfQueueForTesting();
});
