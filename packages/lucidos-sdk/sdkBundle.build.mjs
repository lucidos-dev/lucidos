import { fileURLToPath } from 'node:url';

export function sdkBundleBuildOptions() {
  return {
    absWorkingDir: fileURLToPath(new URL('../../', import.meta.url)),
    entryPoints: ['packages/lucidos-sdk/src/browser.ts'],
    bundle: true,
    jsx: 'automatic',
    jsxImportSource: 'preact',
    alias: {
      '@lucidos/motion': './packages/lucidos-sdk/src/motion.ts',
      '@lucidos/appearance': './packages/lucidos-sdk/src/appearance.ts',
      '@lucidos/tap-press': './packages/lucidos-sdk/src/tapPress.ts',
      '@lucidos/geometry': './packages/lucidos-sdk/src/geometry.ts',
      '@lucidos/disclosure-motion': './packages/lucidos-sdk/src/disclosureMotion.ts',
      '@lucidos/disclosure-roll': './packages/lucidos-sdk/src/disclosureRoll.ts',
      '@lucidos/dropdown-core': './packages/lucidos-sdk/src/DropdownCore.tsx',
    },
    format: 'iife',
    globalName: '__lucidosSDK',
    outfile: 'packages/lucidos-sdk/dist/sdk.js',
    target: 'es2020',
    minify: false,
    sourcemap: true,
    footer: {
      js: 'if(typeof window!=="undefined")window.lucidos=__lucidosSDK.lucidos;',
    },
  };
}
