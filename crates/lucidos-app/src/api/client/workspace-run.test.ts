// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

let core: typeof import('./_core');
let run: typeof import('../../store/workspaceRun');
let paths: typeof import('../../utils/basePath');
let left: typeof import('../../store/leftThreads');

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const switchTo = (workspace: string) => {
  run.endRun();
  paths.bindBasePath(workspace);
  run.startRun();
};
const answer = (body: unknown) => new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } });

beforeEach(async () => {
  vi.resetModules();
  document.head.innerHTML = '<base href="/one/">';
  [core, run, paths, left] = [
    await import('./_core'), await import('../../store/workspaceRun'), await import('../../utils/basePath'), await import('../../store/leftThreads'),
  ];
});
afterEach(() => { vi.unstubAllGlobals(); });

it('sends each request to the workspace that is bound when it is made', async () => {
  const asked: string[] = [];
  vi.stubGlobal('fetch', vi.fn(async (url: string) => { asked.push(url); return answer({}); }));
  await core.json(`${paths.API}/threads`);
  switchTo('two@cloud');
  await core.json(`${paths.API}/threads`);
  expect(asked).toEqual(['/one/api/v1/threads', '/two@cloud/api/v1/threads']);
  expect(paths.REMOTE_GATEWAY).toBe('cloud');
  expect(document.querySelector('base')!.getAttribute('href')).toBe('/two@cloud/');
  expect([paths.HOME_WORKSPACE_ID, paths.HOME_BASE_PATH]).toEqual(['one', '/one']);
});

it('refuses to bind a route that is not a workspace', () => {
  expect(() => paths.bindBasePath('~')).toThrow('Not a workspace route');
});

it('drops a read that answers after the page left, and cancels it', async () => {
  let finish!: (response: Response) => void;
  let signal: AbortSignal | null | undefined;
  vi.stubGlobal('fetch', vi.fn((_url: string, init: RequestInit) => {
    signal = init.signal;
    return new Promise<Response>((resolve) => { finish = resolve; });
  }));
  const after = vi.fn();
  void core.json(`${paths.API}/threads`).then(after, after);
  await settle();
  switchTo('two');
  expect(signal?.aborted).toBe(true);
  finish(answer({}));
  await settle();
  expect(after).not.toHaveBeenCalled();
});

it('lets a sent write finish, and never continues after it', async () => {
  let finish!: (response: Response) => void;
  let signal: AbortSignal | null | undefined;
  vi.stubGlobal('fetch', vi.fn((_url: string, init: RequestInit) => {
    signal = init.signal;
    return new Promise<Response>((resolve) => { finish = resolve; });
  }));
  const after = vi.fn();
  void core.mutatingFetch(`${paths.API}/threads`, { method: 'POST' }).then(after, after);
  await settle();
  switchTo('two');
  expect(signal?.aborted ?? false).toBe(false);
  finish(answer({}));
  await settle();
  expect(after).not.toHaveBeenCalled();
});

it('never continues a body read that finishes after the page left', async () => {
  let finish!: (body: unknown) => void;
  const response = answer({});
  response.json = () => new Promise((resolve) => { finish = resolve; });
  vi.stubGlobal('fetch', vi.fn(async () => response));
  const sent = await core.mutatingFetch(`${paths.API}/threads`, { method: 'POST' });
  const after = vi.fn();
  void sent.json().then(after, after);
  switchTo('two');
  finish({});
  await settle();
  expect(after).not.toHaveBeenCalled();
});

it.each([
  ['its path', (api: string) => [`${api}/threads/shared-a/compose`, { method: 'PUT' }]],
  ['its query', (api: string) => [`${api}/chat/cancel?thread_id=shared-a`, { method: 'POST' }]],
  ['its body', (api: string) => [`${api}/chat/stream`, { method: 'POST', body: '{"thread_id":"shared-a"}' }]],
] as [string, (api: string) => [string, RequestInit]][])('refuses a write that names a left thread in %s', async (_where, request) => {
  const sent = vi.fn(async () => answer({}));
  vi.stubGlobal('fetch', sent);
  await core.mutatingFetch(...request(paths.API));
  left.rememberLeftThreads('one', ['shared-a']);
  switchTo('two');
  await expect(core.mutatingFetch(...request(paths.API))).rejects.toThrow('another workspace');
  expect(sent).toHaveBeenCalledOnce();
  left.provideHeldThreads((id) => id === 'shared-a');
  await core.mutatingFetch(...request(paths.API));
  expect(sent).toHaveBeenCalledTimes(2);
});
