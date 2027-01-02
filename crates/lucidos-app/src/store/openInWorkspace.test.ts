// @vitest-environment jsdom
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { WorkspaceCheck } from './workspaceCheck';

const calls = vi.hoisted((): string[] => []);
const checks = vi.hoisted(() => new Map<string, (check: WorkspaceCheck) => void>());
const replaced = vi.hoisted((): string[] => []);
const broken = vi.hoisted(() => ({ enter: false }));

vi.mock('./workspaceCheck', () => ({
  checkWorkspace: (route: string) => new Promise<WorkspaceCheck>((resolve) => { checks.set(route, resolve); }),
}));
vi.mock('./enterWorkspace', async () => {
  const { bindBasePath } = await import('../utils/basePath');
  return {
    leaveWorkspace: () => { calls.push('leave'); },
    bindWorkspace: (route: string) => { calls.push(`bind ${route}`); bindBasePath(route); },
    enterWorkspace: async (_identity: unknown, land: () => void) => {
      if (broken.enter) throw new Error('no state');
      calls.push('enter');
      land();
    },
  };
});
vi.mock('./actions/pane', () => ({ revealThreadPane: () => {} }));
vi.mock('./actions/hash-deeplink-router', () => ({
  addressOpensSomething: () => false,
  takeAddress: () => () => {},
  landOnThread: async (id: string) => { calls.push(`land ${id}`); },
}));
vi.mock('../utils/documentNavigation', async (original) => ({
  ...await original<typeof import('../utils/documentNavigation')>(),
  loadFreshDocument: (href: string) => { replaced.push(href); },
}));
vi.mock('../utils/clientLog', async (original) => ({
  ...await original<typeof import('../utils/clientLog')>(),
  postHomeClientLog: () => {},
}));

const IN_PLACE: WorkspaceCheck = { kind: 'in-place', identity: {} };
const THREAD = '11111111-1111-4111-8111-111111111111';

let opening: typeof import('./openInWorkspace');
let memory: typeof import('./boundWorkspaceMemory');
let store: typeof import('./store');
let voice: typeof import('./voiceCall');
let uploads: typeof import('./pendingUploads');
let edits: typeof import('./unsavedEdits');
let records: typeof import('./unsentMessageRecords');
let paths: typeof import('../utils/basePath');
let views: typeof import('./boundViews');

beforeAll(async () => {
  vi.resetModules();
  document.head.innerHTML = '<base href="/alpha/">';
  [opening, store, voice, uploads, edits, records, paths, views, memory] = [
    await import('./openInWorkspace'), await import('./store'), await import('./voiceCall'), await import('./pendingUploads'),
    await import('./unsavedEdits'), await import('./unsentMessageRecords'), await import('../utils/basePath'), await import('./boundViews'),
    await import('./boundWorkspaceMemory'),
  ];
  await store.ensureAskDialogsReady();
}, 30_000);

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
  paths.bindBasePath('alpha');
  store.workspaceName.value = 'alpha';
  records._resetUnsentMessageRecordsForTesting();
});

const settle = () => vi.advanceTimersByTimeAsync(100);
const settleWrites = () => vi.advanceTimersByTimeAsync(2_200);
const question = () => store.confirmState.peek();
const entered = (route: string, thread = THREAD) => ['leave', `bind ${route}`, 'enter', `land ${thread}`];

afterEach(async () => {
  if (question().visible) store.settleConfirm(false);
  for (const answer of checks.values()) answer({ kind: 'not-answering' });
  await settle();
  vi.useRealTimers();
  voice.voiceCall.value = { ...voice.voiceCall.peek(), phase: 'idle' };
  uploads.pendingUploads.value = new Map();
  store.toasts.value = [];
  broken.enter = false;
  calls.length = 0;
  replaced.length = 0;
  checks.clear();
});

describe('one switch at a time', () => {
  it('enters only the last of three taps, and a late answer changes nothing', async () => {
    void opening.openInWorkspace({ route: 'bravo', threadId: THREAD });
    void opening.openInWorkspace({ route: 'charlie', threadId: THREAD });
    void opening.openInWorkspace({ route: 'delta', threadId: THREAD });
    checks.get('bravo')!(IN_PLACE);
    await settle();
    expect(checks.has('charlie')).toBe(false);
    checks.get('delta')!(IN_PLACE);
    await settle();
    expect(calls).toEqual(entered('delta'));
    expect(views.boundViews.peek().phase).toBe('shown');
  });

  it('closes an open question when another tap comes, and enters only the new one', async () => {
    const release = edits.holdUnsavedEdit();
    void opening.openInWorkspace({ route: 'bravo', threadId: THREAD });
    checks.get('bravo')!(IN_PLACE);
    await settle();
    expect(question().visible).toBe(true);
    void opening.openInWorkspace({ route: 'charlie', threadId: THREAD });
    expect(question().visible).toBe(false);
    release();
    await settle();
    checks.get('charlie')!(IN_PLACE);
    await settle();
    expect(calls).toEqual(entered('charlie'));
  });

  it('lands in the bound workspace without leaving it', async () => {
    await opening.openInWorkspace({ route: 'alpha', threadId: THREAD });
    expect(calls).toEqual([`land ${THREAD}`]);
  });

  it('stays when a tap on the bound workspace replaces a switch still checking', async () => {
    void opening.openInWorkspace({ route: 'bravo', threadId: THREAD });
    void opening.openInWorkspace({ route: 'alpha', threadId: THREAD });
    checks.get('bravo')!(IN_PLACE);
    await settle();
    expect(calls).toEqual([`land ${THREAD}`]);
  });
});

describe('the check', () => {
  it('leaves the page alone when the workspace does not answer, and offers another try', async () => {
    void opening.openInWorkspace({ route: 'bravo', name: 'notes', threadId: THREAD });
    checks.get('bravo')!({ kind: 'not-answering' });
    await settle();
    expect(calls).toEqual([]);
    const [toast] = store.toasts.peek();
    expect(toast.message).toBe('Could not open this thread. notes is not answering');
    void (toast.action!.onClick as () => void)();
    checks.get('bravo')!(IN_PLACE);
    await settle();
    expect(calls).toEqual(entered('bravo'));
  });

  it.each([
    ['its own page', { kind: 'own-page' } as const, 'bravo', `/bravo/#thread=${THREAD}`],
    ['its own remote page', { kind: 'own-page' } as const, 'bravo@cloud', `/bravo@cloud/?preflight=1#thread=${THREAD}`],
    ['the needs-update page', { kind: 'own-page', href: '/~/?pick&behind=x' } as const, 'bravo@cloud', '/~/?pick&behind=x'],
  ])('opens %s when the client does not fit', async (_name, check, route, href) => {
    void opening.openInWorkspace({ route, threadId: THREAD });
    checks.get(route)!(check);
    await settle();
    expect(replaced).toEqual([href]);
    expect(calls).toEqual([]);
  });
});

it('loads the page again when the switch breaks after leaving', async () => {
  const reload = vi.fn();
  vi.stubGlobal('location', { ...window.location, reload });
  const logged = vi.spyOn(console, 'error').mockImplementation(() => {});
  broken.enter = true;
  try {
    void opening.openInWorkspace({ route: 'bravo', threadId: THREAD });
    checks.get('bravo')!(IN_PLACE);
    await settle();
    expect(calls).toEqual(['leave', 'bind bravo']);
    expect(reload).toHaveBeenCalledOnce();
  } finally {
    logged.mockRestore();
    vi.unstubAllGlobals();
  }
});

interface Loss { lose: () => () => void; says: string }

const LOSSES: Record<'call' | 'upload' | 'edit' | 'text', Loss> = {
  call: {
    lose: () => {
      voice.voiceCall.value = { ...voice.voiceCall.peek(), phase: 'listening' };
      return () => { voice.voiceCall.value = { ...voice.voiceCall.peek(), phase: 'idle' }; };
    },
    says: 'A call is running in alpha. Leaving ends it.',
  },
  upload: {
    lose: () => {
      uploads.addPendingUpload({
        localId: 'u', threadId: THREAD, previewUrl: '', mime: 'image/png', file: new File([], 'u.png'),
        state: { kind: 'uploading', sentBytes: 1, totalBytes: 2 },
      });
      return () => { uploads.pendingUploads.value = new Map(); };
    },
    says: 'An upload is running in alpha. Leaving stops it.',
  },
  edit: {
    lose: () => edits.holdUnsavedEdit(),
    says: 'You have unsaved changes in alpha. Leaving drops them.',
  },
  text: {
    lose: () => {
      records.persistSendingMessage({
        eventId: 'e', threadId: THREAD, sentAt: '', settlement: { kind: 'follow-up' } as never,
        body: { message: 'hello' } as never,
      });
      return () => { records.forgetUnsentMessageRecord('e'); };
    },
    says: 'Your text in alpha is not saved yet. Leave anyway?',
  },
};

const WAYS_OUT = {
  'a switch': { target: { route: 'bravo', threadId: THREAD }, check: IN_PLACE, out: () => calls.includes('leave') },
  'a page that does not fit': {
    target: { route: 'bravo', threadId: THREAD }, check: { kind: 'own-page' } as const, out: () => replaced.length > 0,
  },
  'a page of its own': { target: { route: 'bravo', ownPage: true }, check: IN_PLACE, out: () => replaced.length > 0 },
};

describe.each(Object.entries(LOSSES))('leaving with a loss: %s', (_loss, { lose, says }) => {
  it.each(Object.entries(WAYS_OUT))('asks before %s, and Stay keeps everything', async (_way, { target, check, out }) => {
    const settled = lose();
    void opening.openInWorkspace(target);
    checks.get('bravo')!(check);
    await settleWrites();
    expect(question()).toMatchObject({ visible: true, message: says, okLabel: 'Leave anyway', cancelLabel: 'Stay' });
    store.settleConfirm(false);
    await settle();
    expect(out()).toBe(false);
    expect(paths.WORKSPACE_ID).toBe('alpha');
    settled();
  });

  it.each(Object.entries(WAYS_OUT))('leaves for %s after Leave anyway', async (_way, { target, check, out }) => {
    const settled = lose();
    void opening.openInWorkspace(target);
    checks.get('bravo')!(check);
    await settleWrites();
    store.settleConfirm(true);
    await settle();
    expect(out()).toBe(true);
    settled();
  });
});

it('asks once for everything that would be lost', async () => {
  const settled = Object.values(LOSSES).map(({ lose }) => lose());
  void opening.openInWorkspace({ route: 'bravo' });
  checks.get('bravo')!(IN_PLACE);
  await settleWrites();
  expect(question().message.split('\n\n')).toEqual(Object.values(LOSSES).map(({ says }) => says));
  for (const done of settled) done();
});

it('does not ask when the text is accepted within two seconds', async () => {
  const accepted = LOSSES.text.lose();
  void opening.openInWorkspace({ route: 'bravo', threadId: THREAD });
  checks.get('bravo')!(IN_PLACE);
  await vi.advanceTimersByTimeAsync(1_000);
  expect(calls).toEqual([]);
  accepted();
  await settle();
  expect(question().visible).toBe(false);
  expect(calls).toEqual(entered('bravo'));
});

it('acts at once at home, and after going home from another workspace', async () => {
  const act = vi.fn();
  opening.inHomeWorkspace({ act, hash: '' });
  expect(act).toHaveBeenCalledOnce();
  paths.bindBasePath('bravo');
  opening.inHomeWorkspace({ act, hash: '' });
  expect(act).toHaveBeenCalledOnce();
  checks.get('alpha')!(IN_PLACE);
  await settle();
  expect(calls).toEqual(['leave', 'bind alpha', 'enter']);
  expect(act).toHaveBeenCalledTimes(2);
});

it('carries what to open home on a fresh page, which does not go back to the other workspace', async () => {
  const act = vi.fn();
  paths.bindBasePath('bravo');
  memory.rememberBoundWorkspace('bravo');
  opening.inHomeWorkspace({ act, hash: '#notification=n-1' });
  checks.get('alpha')!({ kind: 'own-page' });
  await settle();
  expect(replaced).toEqual(['/alpha/#notification=n-1']);
  expect(memory.rememberedBoundWorkspace()).toBeNull();
  expect(act).not.toHaveBeenCalled();
});
