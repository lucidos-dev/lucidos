// @vitest-environment jsdom
import { afterAll, beforeAll, expect, it, vi } from 'vitest';
import { Signal as AnySignal, type Signal } from '@preact/signals';

vi.mock('./startup', () => ({ startClient: () => () => {} }));

const SOURCES = import.meta.glob<string>(['../**/*.{ts,tsx}', '!../**/*.test.*', '!../main.tsx', '!../test-*'], { query: '?raw', import: 'default', eager: true });
const MODULES = import.meta.glob(['../**/*.{ts,tsx}', '!../**/*.test.*', '!../main.tsx', '!../test-*']);
const REGISTERS_STATE = /\bworkspace(Signal|State|Map|Set|Reset)\b/;
const stateModules = Object.keys(SOURCES).filter((path) => REGISTERS_STATE.test(SOURCES[path]) && !path.endsWith('/workspaceState.ts')).sort();

type Read = () => unknown;
interface Registered { at: string; read: Read; dirty: () => void }
interface Client {
  state: Registered[];
  store: typeof import('./store');
  drafts: typeof import('./composeDrafts');
  entering: typeof import('./enterWorkspace');
}

const IDENTITY = { session: { paired: true, local: true } };
interface Disk { local: Map<string, string>; session: Map<string, string> }
const disk: Disk = { local: new Map(), session: new Map() };
const copyOf = ({ local, session }: Disk): Disk => ({ local: new Map(local), session: new Map(session) });

function newStorage(data: Map<string, string>): Storage {
  class PageStorage {
    get length() { return data.size; }
    key(index: number) { return [...data.keys()][index] ?? null; }
    getItem(key: string) { return data.get(key) ?? null; }
    setItem(key: string, value: string) { data.set(key, String(value)); }
    removeItem(key: string) { data.delete(key); }
    clear() { data.clear(); }
  }
  return new PageStorage();
}

const JUNK = 'left over from another workspace';

function createdAt(): string {
  const frame = new Error().stack!.split('\n').find((line) => /\/src\//.test(line) && !/workspaceState|workspaceRoundTrip/.test(line));
  return frame?.replace(/^.*\/src\//, '').replace(/\?[^:]*/, '').replace(/\)$/, '') ?? 'unknown';
}

async function freshClient(workspace: string, { local, session }: Disk): Promise<Client> {
  vi.resetModules();
  vi.stubGlobal('localStorage', newStorage(local));
  vi.stubGlobal('sessionStorage', newStorage(session));
  document.head.innerHTML = `<base href="/${workspace}/">`;
  const state: Registered[] = [];
  vi.doMock('./workspaceState', async (original) => {
    const actual = await original<typeof import('./workspaceState')>();
    const note = (read: Read, dirty: () => void) => { state.push({ at: createdAt(), read, dirty }); };
    return {
      ...actual,
      workspaceSignal: <T>(first: () => T): Signal<T> => {
        const made = actual.workspaceSignal(first);
        note(() => made.peek(), () => { made.value = JUNK as T; });
        return made;
      },
      workspaceState: <T>(first: () => T) => {
        const made = actual.workspaceState(first);
        note(() => made.current, () => { made.current = JUNK as T; });
        return made;
      },
      workspaceMap: <K, V>(first?: () => Iterable<readonly [K, V]>) => {
        const made = actual.workspaceMap(first);
        note(() => made, () => { made.set(JUNK as K, JUNK as V); });
        return made;
      },
      workspaceSet: <T>(first?: () => Iterable<T>) => {
        const made = actual.workspaceSet(first);
        note(() => made, () => { made.add(JUNK as T); });
        return made;
      },
    };
  });
  const { installWorkspaceStorage } = await import('../utils/workspaceStorage');
  installWorkspaceStorage(localStorage, workspace);
  const store = await import('./store');
  const [drafts, entering] = [await import('./composeDrafts'), await import('./enterWorkspace')];
  for (const path of stateModules) await MODULES[path]();
  return { state, store, drafts, entering };
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

const EARLIEST_TIME = Date.parse('2020-01-01');

function plain(value: unknown, seen = new Set<object>()): unknown {
  if (typeof value === 'string') return UUID.test(value) ? '<uuid>' : value;
  if (typeof value === 'number' && value > EARLIEST_TIME) return '<time>';
  if (typeof value === 'function') return '<function>';
  if (typeof value !== 'object' || value === null) return value;
  if (seen.has(value)) return '<again>';
  seen.add(value);
  if (value instanceof Map) return { map: [...value].map(([key, item]) => [plain(key, seen), plain(item, seen)]) };
  if (value instanceof Set) return { set: [...value].map((item) => plain(item, seen)) };
  if (Array.isArray(value)) return value.map((item) => plain(item, seen));
  if (value instanceof AnySignal) return { signal: plain(value.peek(), seen) };
  const kind = (value.constructor as { name: string } | undefined)?.name ?? 'Object';
  if (kind !== 'Object') return `<${kind}>`;
  return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, plain(item, seen)]));
}

const snapshot = ({ state }: Client) => state.map(({ at, read }) => ({ at, value: plain(read()) }));
const storedFor = (workspace: string, { local } = disk) => [...local].filter(([key]) => key.startsWith(`ws:${workspace}:`)).sort();

const STORED = {
  alpha: {
    'lucidos-thread-channel-filter': '["chat"]', 'lucidos-selected-repo-ids': '["alpha-repo"]', 'lucidos-steps-expanded-v2': 'false',
    'lucidos-thread-drawer-open': 'true', 'lucidos-diff-side-by-side': 'true', 'lucidos-active-menu-item': 'files',
    'lucidos-whats-new-seen-release': '1.0.0', 'lucidos-file-preview-source': 'true',
  },
  bravo: {
    'lucidos-thread-channel-filter': '["trigger"]', 'lucidos-selected-repo-ids': '["bravo-repo"]', 'lucidos-steps-expanded-v2': 'true',
    'lucidos-thread-drawer-open': 'false', 'lucidos-diff-side-by-side': 'false', 'lucidos-active-menu-item': 'apps',
    'lucidos-whats-new-seen-release': '2.0.0', 'lucidos-file-preview-wrap': 'false',
  },
};

beforeAll(() => {
  vi.stubGlobal('fetch', vi.fn(() => new Promise(() => {})));
  for (const [workspace, values] of Object.entries(STORED)) {
    for (const [key, value] of Object.entries(values)) disk.local.set(`ws:${workspace}:${key}`, value);
  }
});
afterAll(() => {
  vi.doUnmock('./workspaceState');
  vi.unstubAllGlobals();
});

it('gives every registered state its fresh value after A, B, A, and writes nothing into A while B is bound', async () => {
  const page = await freshClient('alpha', disk);
  expect(page.state.length).toBeGreaterThan(400);
  const pageStorage = { localStorage, sessionStorage };

  const freshLoad = async (workspace: string, from: Disk) => {
    const client = await freshClient(workspace, from);
    await client.entering.enterWorkspace(IDENTITY);
    const state = snapshot(client);
    client.entering.leaveWorkspace();
    for (const [name, storage] of Object.entries(pageStorage)) vi.stubGlobal(name, storage);
    return state;
  };
  const changeTo = async (workspace: string) => {
    page.entering.leaveWorkspace();
    for (const { dirty } of page.state) dirty();
    const atLeave = copyOf(disk);
    const leftAlpha = storedFor('alpha', atLeave);
    page.entering.bindWorkspace(workspace);
    await page.entering.enterWorkspace(IDENTITY);
    const switched = snapshot(page);
    return { switched, fresh: await freshLoad(workspace, atLeave), leftAlpha };
  };
  const use = (workspace: string) => {
    page.drafts.patchDraft('shared-thread', { text: `typed in ${workspace}` });
    page.store.setFocusedThread('shared-thread');
    page.store.setSelectedRepoIds(new Set([`${workspace}-picked`]));
  };

  const first = await changeTo('bravo');
  expect(first.switched).toEqual(first.fresh);
  use('bravo');
  expect(storedFor('bravo')).toContainEqual(['ws:bravo:lucidos-selected-repo-ids', '["bravo-picked"]']);

  const back = await changeTo('alpha');
  expect(back.switched).toEqual(back.fresh);
  expect(back.switched).not.toEqual(first.switched);
  expect(back.leftAlpha).toEqual(first.leftAlpha);

  const again = await changeTo('bravo');
  expect(again.switched).toEqual(again.fresh);
  expect(again.switched).not.toEqual(first.switched);
}, 60_000);
