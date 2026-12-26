import { describe, expect, it } from 'vitest';
import { build } from 'esbuild';
import { sdkBundleBuildOptions } from '../../../../../packages/lucidos-sdk/sdkBundle.build.mjs';

describe('SDK model picker dependency boundary', () => {
  it('bundles the shared picker without host stores or runtime adapters', async () => {
    const result = await build({
      absWorkingDir: sdkBundleBuildOptions().absWorkingDir,
      entryPoints: ['crates/lucidos-app/src/components/shared/ModelSelectionPicker.tsx',
        'crates/lucidos-app/src/components/shared/dropdownPresentation.tsx',
        'packages/lucidos-sdk/src/modelPicker.tsx'],
      bundle: true,
      write: false,
      outdir: 'unused',
      metafile: true,
      jsx: 'automatic',
      jsxImportSource: 'preact',
      alias: sdkBundleBuildOptions().alias,
    });
    const inputs = Object.keys(result.metafile!.inputs);
    expect(inputs.filter(path => /\/(store\/models|utils\/(viewport|tauri|motion)|hooks\/useHidePanelWebviewWhile)\.ts$/.test(path))).toEqual([]);
    expect(inputs.filter(path => path.includes('@tauri-apps'))).toEqual([]);
  });
});
