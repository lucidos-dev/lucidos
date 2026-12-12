import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { loadConfigFromFile } from 'vite';
import tsconfig from '../../tsconfig.json';

const fs = await vi.importActual<{
  mkdtemp(prefix: string): Promise<string>;
  mkdir(path: string): Promise<unknown>;
  readFile(path: string, encoding: 'utf8'): Promise<string>;
  rm(path: string, options: { recursive: true; force: true }): Promise<void>;
  writeFile(path: string, content: string): Promise<void>;
}>('node:fs/promises');
const os = await vi.importActual<{ tmpdir(): string }>('node:os');
const path = await vi.importActual<{ join(...parts: string[]): string }>('node:path');

type BuildPlugin = {
  name: string;
  writeBundle?: (options: { dir: string }, bundle: Record<string, unknown>) => void;
};

const PLACEHOLDER = '__LUCIDOS_BUILD_ID__';
const CONFIG_LOAD_TIMEOUT_MS = 20_000;
const aliases = {
  '@lucidos/appearance': 'appearance.ts',
  '@lucidos/event-stream': 'eventStream.ts',
  '@lucidos/find': 'find.ts',
  '@lucidos/font-faces': 'fontFaces.ts',
  '@lucidos/geometry': 'geometry.ts',
  '@lucidos/link-press-guard': 'linkPressGuard.ts',
  '@lucidos/one-sound': 'oneSound.ts',
  '@lucidos/pull-to-refresh': 'pullToRefresh.ts',
  '@lucidos/spinner-sync': 'spinnerSync.ts',
  '@lucidos/text-entry': 'textEntry.ts',
  '@lucidos/tooltip': 'tooltip.ts',
} as const;

async function config() {
  const loaded = await loadConfigFromFile({ command: 'build', mode: 'production' }, 'vite.config.ts');
  if (!loaded) throw new Error('Vite did not load the frontend build configuration');
  return loaded.config;
}

const VITE_CONFIG_BUNDLE_TIMEOUT_MS = 30_000;

describe('frontend build contracts', { timeout: VITE_CONFIG_BUNDLE_TIMEOUT_MS }, () => {
  let out: string;

  beforeAll(async () => { out = await fs.mkdtemp(path.join(os.tmpdir(), 'vite-contract-')); });
  afterEach(() => vi.unstubAllEnvs());
  afterAll(async () => { if (out) await fs.rm(out, { recursive: true, force: true }); });

  it('resolves shared SDK subpaths directly to their own modules in Vite and tsc', async () => {
    const viteAliases = (await config()).resolve?.alias;
    expect(viteAliases).toBeDefined();
    const lookup = (name: string) => Array.isArray(viteAliases)
      ? viteAliases.find(({ find }) => find === name)?.replacement
      : (viteAliases as Readonly<Record<string, string>> | undefined)?.[name];
    for (const [name, file] of Object.entries(aliases)) {
      const target = `packages/lucidos-sdk/src/${file}`;
      expect(lookup(name)?.endsWith(`/${target}`), name).toBe(true);
      expect(tsconfig.compilerOptions.paths[name as keyof typeof aliases], name).toEqual([`../../${target}`]);
    }
  }, CONFIG_LOAD_TIMEOUT_MS);

  async function stampedFixture(loaded: Awaited<ReturnType<typeof config>>, dir: string, publicCopy: boolean, names: string[]) {
    await fs.mkdir(dir);
    if (!publicCopy) await fs.writeFile(`${dir}/sw.js`, `const BUILD_ID = '${PLACEHOLDER}';`);
    for (const name of names) await fs.writeFile(`${dir}/${name}`, `export const CLIENT_BUILD_ID = '${PLACEHOLDER}';`);
    const bundle = Object.fromEntries(names.map((name) => [name, {}]));
    const options: unknown[] = loaded.plugins ?? [];
    const plugins = options.flat(Infinity).filter(Boolean) as BuildPlugin[];
    const applicable = new Set(publicCopy ? ['lucidos-sync-public-dir', 'lucidos-sw-stamp'] : ['lucidos-sw-stamp']);
    for (const plugin of plugins) {
      if (applicable.has(plugin.name)) plugin.writeBundle?.({ dir }, bundle);
    }
    const sw = await fs.readFile(`${dir}/sw.js`, 'utf8');
    const id = /const BUILD_ID = ['"]([^'"]+)['"]/.exec(sw)?.[1];
    expect(id).toMatch(/^[a-f0-9]+$/);
    for (const name of names) {
      expect(await fs.readFile(`${dir}/${name}`, 'utf8')).toBe(`export const CLIENT_BUILD_ID = '${id}';`);
    }
    return { id, sw, sourcemap: loaded.build?.sourcemap };
  }

  it('copies public files before stamping the worker and bundle with one stable, content-addressed id', async () => {
    vi.stubEnv('LUCIDOS_ATOMIC_DIST', '1');
    vi.stubEnv('LUCIDOS_E2E_COVERAGE', '');
    const loaded = await config();
    const first = await stampedFixture(loaded, `${out}/first`, true, ['entry-1.js', 'shell-1.js']);
    const same = await stampedFixture(loaded, `${out}/same`, true, ['shell-1.js', 'entry-1.js']);
    const changed = await stampedFixture(loaded, `${out}/changed`, true, ['entry-2.js', 'shell-1.js']);
    expect(same.sw).toBe(first.sw);
    expect(changed.id).not.toBe(first.id);
    expect(changed.sw).not.toBe(first.sw);
    expect(first.sourcemap).toBe(false);
  }, CONFIG_LOAD_TIMEOUT_MS);

  it('preserves byte offsets with a fixed-width build id and hidden coverage maps', async () => {
    vi.stubEnv('LUCIDOS_ATOMIC_DIST', '');
    vi.stubEnv('LUCIDOS_E2E_COVERAGE', '1');
    const coverage = await stampedFixture(await config(), `${out}/coverage`, false, ['entry-1.js']);
    expect(coverage.id).toHaveLength(PLACEHOLDER.length);
    expect(coverage.sourcemap).toBe('hidden');
  }, CONFIG_LOAD_TIMEOUT_MS);
});
