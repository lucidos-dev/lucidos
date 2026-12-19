import { describe, expect, it, vi } from 'vitest';
import { build } from 'esbuild';
import { sdkBundleBuildOptions } from '../../../../../packages/lucidos-sdk/sdkBundle.build.mjs';

const { readFileSync } = await vi.importActual<{
  readFileSync(path: URL, encoding: 'utf8'): string;
}>('node:fs');
const repo = new URL('../../../../../', import.meta.url);

function hostBundleInputs(): string[] {
  const rust = readFileSync(new URL('crates/lucidos-core/src/engine/git_ops/restart_detection.rs', repo), 'utf8');
  const inventory = /const SDK_HOST_BUNDLE_INPUTS: &\[&str\] = &\[([^\]]*)\]/.exec(rust)?.[1];
  expect(inventory, 'restart detection must declare SDK_HOST_BUNDLE_INPUTS').toBeDefined();
  return Array.from(inventory!.matchAll(/"([^"]+)"/g), ([, path]) => path).sort();
}

describe('shared SDK component dependency boundary', () => {
  it('rebuilds the SDK for exactly the host sources its real bundle imports', async () => {
    const { metafile } = await build({ ...sdkBundleBuildOptions(), write: false, metafile: true });
    const graph = metafile!.inputs;
    const inputs = Object.keys(graph);
    const sdk = 'packages/lucidos-sdk/src';
    expect(graph[`${sdk}/select.tsx`].imports.map(edge => edge.path)).toContain(`${sdk}/DropdownCore.tsx`);
    expect(graph[`${sdk}/disclosure.ts`].imports.map(edge => edge.path)).toContain(`${sdk}/disclosureRoll.ts`);
    expect(inputs.filter(path => path.startsWith('crates/lucidos-app/src/')).sort()).toEqual(hostBundleInputs());
    expect(inputs.filter(path => path.includes('@tauri-apps') ||
      /\/lucidos-app\/src\/(?:store\/(?:index|models)|utils\/(?:viewport|tauri|motion)|hooks\/useHidePanelWebviewWhile)\.ts$/.test(path))).toEqual([]);
  });

  it('resolves the host Dropdown to the same core without making its host adapters SDK dependencies', () => {
    const host = 'crates/lucidos-app/src/components/shared/Dropdown.tsx';
    const source = readFileSync(new URL(host, repo), 'utf8');
    expect(source).toMatch(/import\s+\{[^}]*\bDropdownCore\b[^}]*\}\s+from '@lucidos\/dropdown-core'/);
    expect(sdkBundleBuildOptions().alias['@lucidos/dropdown-core']).toBe('./packages/lucidos-sdk/src/DropdownCore.tsx');
    expect(hostBundleInputs()).not.toContain(host);
  });

  it('uses the SDK disclosure roll engine in the host without bundling the host adapter', async () => {
    const host = 'crates/lucidos-app/src/components/shared/Disclosure.tsx';
    const { absWorkingDir, alias } = sdkBundleBuildOptions();
    const { metafile } = await build({ absWorkingDir, alias, entryPoints: [host], bundle: true,
      write: false, metafile: true, external: ['../../utils/motion', 'preact', 'preact/*'],
      jsx: 'automatic', jsxImportSource: 'preact' });
    expect(Object.keys(metafile!.inputs)).toContain('packages/lucidos-sdk/src/disclosureRoll.ts');
  });
});
