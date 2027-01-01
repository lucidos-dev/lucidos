/// <reference types="vitest/config" />
import { defineConfig, type Plugin } from 'vite';
import preact from '@preact/preset-vite';
import { resolve } from 'path';
import fs from 'fs';
import crypto from 'crypto';
import { chunkBudget, underDevBuildWatch } from './vite/chunkBudget';
import { smallLazyChunk, smallLazyChunks } from './vite/smallLazyChunks';
import { shellChunkPreload } from './vite/shellChunkPreload';
import { inlineBootScript } from './vite/inlineBootScript';
import { layoutMediaPlugin } from './vite/layoutMediaPlugin';
import { engineConstant, readHeadCommit, sourceCommitStamp } from './vite/sourceCommitStamp';
import { installedClientInventory } from './vite/installedClientInventory';
import { emojiDataModule } from './vite/emojiData';
import { ensureGenerated } from './vite/ensureGenerated';
import { frontendPreviewPath, previewPathFromEnv } from './vite/frontendPreviewPath';
import { BUILD_ID_ENV, DIST_FOLDER_ENV, publishDistFolder, publishStagedDist } from './atomic-dist.mjs';

ensureGenerated(resolve(__dirname, '../..'));

const VITE_PORT = parseInt(process.env.VITE_PORT || '5173');

const previewPath = previewPathFromEnv(process.env);
function resolveTlsFile(localName: string, envVar: string | undefined): string | undefined {
  const localPath = resolve(__dirname, '../../.certs', localName);
  if (fs.existsSync(localPath)) return localPath;
  if (envVar && fs.existsSync(envVar)) return envVar;
  return undefined;
}
const certFile = resolveTlsFile('cert.pem', process.env.LUCIDOS_TLS_CERT);
const keyFile = resolveTlsFile('key.pem', process.env.LUCIDOS_TLS_KEY);

const serving = {
  host: true as const,
  ...(!previewPath && certFile && keyFile && {
    https: { cert: fs.readFileSync(certFile), key: fs.readFileSync(keyFile) },
  }),
};

function suppressMergeReload(): Plugin {
  const timestamps: number[] = [];
  const BURST_WINDOW = 300;
  const BURST_THRESHOLD = 3;
  const SUPPRESS_WINDOW = 5000;
  let suppressUntil = 0;

  return {
    name: 'suppress-merge-reload',
    handleHotUpdate({ file, server }) {
      const now = Date.now();
      if (!file.endsWith('.css')) {
        timestamps.push(now);
        while (timestamps.length > 0 && now - timestamps[0] > BURST_WINDOW) {
          timestamps.shift();
        }
        if (timestamps.length >= BURST_THRESHOLD) {
          suppressUntil = now + SUPPRESS_WINDOW;
          timestamps.length = 0;
        }
      }

      if (now < suppressUntil) {
        if (file.endsWith('.css')) return undefined;
        server.ws.send({ type: 'custom', event: 'lucidos:update-available' });
        return [];
      }
      return undefined;
    },
  };
}

const BUILD_ID_PLACEHOLDER = '__LUCIDOS_BUILD_ID__';

function buildIdVirtualModule(): Plugin {
  const moduleId = 'virtual:build-id';
  const resolvedId = '\0' + moduleId;
  return {
    name: 'lucidos-build-id',
    resolveId(id) {
      if (id === moduleId) return resolvedId;
    },
    load(id) {
      if (id === resolvedId) {
        return `export const CLIENT_BUILD_ID = '${BUILD_ID_PLACEHOLDER}';`;
      }
    },
  };
}

function stampServiceWorker(): Plugin {
  return {
    name: 'lucidos-sw-stamp',
    apply: 'build',
    writeBundle(options, bundle) {
      const outDir = options.dir ?? resolve(__dirname, 'dist');
      const swPath = resolve(outDir, 'sw.js');
      if (!fs.existsSync(swPath)) return;
      const assetNames = Object.keys(bundle).sort().join('\n');
      const idLength = process.env.LUCIDOS_E2E_COVERAGE ? BUILD_ID_PLACEHOLDER.length : 12;
      const buildId = crypto.createHash('sha256').update(assetNames).digest('hex').slice(0, idLength);
      const stamp = (filePath: string): void => {
        if (!fs.existsSync(filePath)) return;
        const src = fs.readFileSync(filePath, 'utf-8');
        if (!src.includes(BUILD_ID_PLACEHOLDER)) return;
        fs.writeFileSync(filePath, src.replaceAll(BUILD_ID_PLACEHOLDER, buildId));
      };
      stamp(swPath);
      for (const name of Object.keys(bundle)) {
        if (name.endsWith('.js') || name.endsWith('.html')) stamp(resolve(outDir, name));
      }
    },
  };
}

const APPEARANCE_BOOT_MARKER = '<!-- lucidos:appearance-boot -->';

function inlineAppearanceBoot(): Plugin {
  const bundlePath = resolve(
    __dirname, '../../packages/lucidos-sdk/dist/appearance-boot.host.js',
  );
  return {
    name: 'lucidos-appearance-boot',
    transformIndexHtml(html) {
      if (!html.includes(APPEARANCE_BOOT_MARKER)) {
        throw new Error(
          `index.html is missing ${APPEARANCE_BOOT_MARKER}, so the appearance boot `
          + 'script has nowhere to go.',
        );
      }
      if (!fs.existsSync(bundlePath)) {
        throw new Error(
          `${bundlePath} is missing. Run: ./scripts/codegen.sh`,
        );
      }
      return inlineBootScript(html, APPEARANCE_BOOT_MARKER, fs.readFileSync(bundlePath, 'utf-8'));
    },
  };
}

function syncPublicDir(): Plugin {
  const enabled = !!process.env.LUCIDOS_ATOMIC_DIST;
  const publicDir = resolve(__dirname, 'public');
  return {
    name: 'lucidos-sync-public-dir',
    apply: 'build',
    writeBundle(options) {
      if (!enabled || !fs.existsSync(publicDir)) return;
      const outDir = options.dir ?? resolve(__dirname, 'dist');
      fs.cpSync(publicDir, outDir, { recursive: true });
    },
  };
}

function atomicDistPublish(): Plugin {
  const enabled = !!process.env.LUCIDOS_ATOMIC_DIST;
  return {
    name: 'lucidos-atomic-dist-publish',
    apply: 'build',
    config() {
      if (enabled) return { build: { outDir: 'dist.staging' } };
    },
    closeBundle() {
      if (!enabled) return;
      const folder = process.env[DIST_FOLDER_ENV];
      const buildId = process.env[BUILD_ID_ENV];
      const sdk = { [engineConstant('SERVED_SDK_DIR')]: resolve(__dirname, '../../packages/lucidos-sdk/dist') };
      if (!(folder ? publishDistFolder(__dirname, folder, buildId, sdk) : publishStagedDist(__dirname, buildId))) {
        console.warn('[atomic-dist] staged build has no index.html, so the previous dist/ stays');
      }
    },
  };
}

export default defineConfig({
  base: previewPath ?? './',
  plugins: [
    ...(previewPath ? [frontendPreviewPath(previewPath, process.env.LUCIDOS_FRONTEND_PREVIEW_WORKSPACE_ID!)] : []),
    buildIdVirtualModule(), emojiDataModule(), suppressMergeReload(), inlineAppearanceBoot(), syncPublicDir(),
    stampServiceWorker(), preact(), smallLazyChunks(underDevBuildWatch(process.env, process.ppid)), chunkBudget(underDevBuildWatch(process.env, process.ppid)),
    shellChunkPreload(),
    sourceCommitStamp(!!process.env.LUCIDOS_ATOMIC_DIST, () => readHeadCommit(__dirname), resolve(__dirname, 'dist')),
    installedClientInventory(resolve(__dirname, 'dist'), resolve(__dirname, 'public'), () => {
      const constants = fs.readFileSync(resolve(__dirname, '../../packages/lucidos-sdk/src/generated/engine-constants.ts'), 'utf8');
      const match = /^export const WORKSPACE_CLIENT_VERSION = (\d+);$/m.exec(constants);
      if (!match) throw new Error('Missing generated workspace-client version');
      return Number(match[1]);
    }),
    atomicDistPublish(),
  ],
  css: { postcss: { plugins: [layoutMediaPlugin()] } },
  build: {
    chunkSizeWarningLimit: Infinity,
    target: 'es2022',
    sourcemap: process.env.LUCIDOS_E2E_COVERAGE ? 'hidden' : false,
    rollupOptions: {
      output: {
        onlyExplicitManualChunks: true,
        manualChunks(id) {
          const assigned = smallLazyChunk(id);
          if (assigned) return assigned;
          if (id.includes('/src/components/plugins/')) return 'plugins';
          if (id.endsWith('/src/components/settings/SettingsView.tsx')
            || id.endsWith('/src/components/settings/NotifyWhenNeededRow.tsx')
            || id.endsWith('/src/store/actions/notify-when-needed-offer.ts')) return 'SettingsView';
          if (id.endsWith('/src/components/layout/BrandMenuRows.tsx')
            || id.endsWith('/src/components/layout/ActivityMenuRows.tsx')
            || id.endsWith('/src/components/layout/NotificationsMenuRows.tsx')
            || id.endsWith('/src/components/layout/WorkspaceMenuRows.tsx')
            || id.endsWith('/src/components/layout/WorkspaceSwitcher.tsx')
            || id.endsWith('/src/components/layout/WorkspaceActionRow.tsx')
            || id.endsWith('/src/store/actions/landingLaneRow.ts')
            || id.endsWith('/src/utils/remoteWorkspaceOpen.ts')) return 'BrandMenuRows';
          if (id.endsWith('/src/components/picker/WorkspacePicker.tsx')
            || id.endsWith('/src/components/shared/WorkspaceClientMismatchDialog.ts')) return 'workspace-picker';
          if (id.endsWith('/src/store/approvalKey.ts')
            || id.endsWith('/src/utils/p256Fallback.ts')
            || id.endsWith('/src/utils/hmacSha256.ts')
            || id.endsWith('/src/components/shared/ApprovalOobModal.tsx')
            || id.endsWith('/src/components/picker/PairingApprovalSetup.tsx')
            || id.endsWith('/src/api/client/pairing.ts')
            || id.endsWith('/src/components/shared/DiagnosticDialog.tsx')
            || id.endsWith('/src/api/client/diagnostics.ts')) return 'owner-approval';
          if (/\/src\/(?:components\/terminal\/|terminal\/)/.test(id)) return 'terminal';
          if (id.endsWith('/src/utils/highlightLibrary.ts')) return 'highlight';
          if (id.endsWith('/src/utils/markdownLibraries.ts')
            || id.endsWith('/src/utils/bareHtmlTags.ts')) return 'marked';
          if (id.endsWith('/src/components/chat/EmojiPicker.tsx')
            || id.endsWith('/src/components/chat/emojiSearch.ts') || id.includes('virtual:emoji-data')) return 'emoji-picker';
          if (id.includes('commonjsHelpers')) return 'vendor';
          if (id.includes('node_modules')) {
            if (id.includes('highlight.js')) return 'highlight';
            if (id.includes('marked') || id.includes('dompurify')) return 'marked';
            if (id.includes('jsqr')) return 'jsqr';
            if (id.includes('@xterm')) return 'terminal';
            return 'vendor';
          }
        },
      },
    },
  },
  test: {
    setupFiles: ['src/test-setup.ts'],
    pool: 'threads',
    projects: [
      { extends: true, test: { name: 'app', include: ['src/**/*.test.ts', 'src/**/*.test.tsx', 'e2e/**/*.test.ts'] } },
      {
        extends: true,
        resolve: { alias: { '@lucidos/motion': resolve(__dirname, '../../packages/lucidos-sdk/src/motion.ts') } },
        test: { name: 'sdk', include: ['../../packages/lucidos-sdk/src/**/*.test.ts'] },
      },
    ],
  },
  resolve: {
    alias: {
      '@': resolve(__dirname, 'src'),
      '@lucidos/restore-generation': resolve(__dirname, '../../packages/lucidos-sdk/src/_restoreGeneration.ts'),
      '@lucidos/sdk': resolve(__dirname, '../../packages/lucidos-sdk/src/index.ts'),
      '@lucidos/appearance': resolve(__dirname, '../../packages/lucidos-sdk/src/appearance.ts'),
      '@lucidos/disclosure-motion': resolve(__dirname, '../../packages/lucidos-sdk/src/disclosureMotion.ts'),
      '@lucidos/disclosure-roll': resolve(__dirname, '../../packages/lucidos-sdk/src/disclosureRoll.ts'),
      '@lucidos/dropdown-core': resolve(__dirname, '../../packages/lucidos-sdk/src/DropdownCore.tsx'),
      '@lucidos/font-faces': resolve(__dirname, '../../packages/lucidos-sdk/src/fontFaces.ts'),
      '@lucidos/geometry': resolve(__dirname, '../../packages/lucidos-sdk/src/geometry.ts'),
      '@lucidos/motion': resolve(__dirname, 'src/utils/motion.ts'),
      '@lucidos/tooltip': resolve(__dirname, '../../packages/lucidos-sdk/src/tooltip.ts'),
      '@lucidos/event-stream': resolve(__dirname, '../../packages/lucidos-sdk/src/eventStream.ts'),
      '@lucidos/find': resolve(__dirname, '../../packages/lucidos-sdk/src/find.ts'),
      '@lucidos/text-entry': resolve(__dirname, '../../packages/lucidos-sdk/src/textEntry.ts'),
      '@lucidos/pull-to-refresh': resolve(__dirname, '../../packages/lucidos-sdk/src/pullToRefresh.ts'),
      '@lucidos/segmented-control': resolve(__dirname, '../../packages/lucidos-sdk/src/segmentedControl.ts'),
      '@lucidos/spinner-sync': resolve(__dirname, '../../packages/lucidos-sdk/src/spinnerSync.ts'),
      '@lucidos/pane-swipe': resolve(__dirname, '../../packages/lucidos-sdk/src/paneSwipe.ts'),
      '@lucidos/tap-press': resolve(__dirname, '../../packages/lucidos-sdk/src/tapPress.ts'),
      '@lucidos/link-press-guard': resolve(__dirname, '../../packages/lucidos-sdk/src/linkPressGuard.ts'),
      '@lucidos/web-link': resolve(__dirname, '../../packages/lucidos-sdk/src/webLink.ts'),
      '@lucidos/app-scroll': resolve(__dirname, '../../packages/lucidos-sdk/src/appScroll.ts'),
      '@lucidos/context-menu': resolve(__dirname, '../../packages/lucidos-sdk/src/contextMenu.ts'),
      '@lucidos/widget-frame': resolve(__dirname, '../../packages/lucidos-sdk/src/widgetFrame.ts'),
      '@lucidos/haptic': resolve(__dirname, '../../packages/lucidos-sdk/src/haptic.ts'),
      '@lucidos/one-sound': resolve(__dirname, '../../packages/lucidos-sdk/src/oneSound.ts'),
      '@lucidos/agent-catalog': resolve(__dirname, '../../packages/lucidos-sdk/src/generated/agent-catalog.ts'),
      '@lucidos/preference-catalog': resolve(__dirname, '../../packages/lucidos-sdk/src/generated/preference-catalog.ts'),
      '@lucidos/engine-constants': resolve(__dirname, '../../packages/lucidos-sdk/src/generated/engine-constants.ts'),
    },
  },
  server: {
    ...serving,
    port: VITE_PORT,
    strictPort: true,
    hmr: previewPath ? {} : {
      port: VITE_PORT,
      protocol: 'https' in serving ? 'wss' : 'ws',
    },
    ...(previewPath && { allowedHosts: true }),
  },
  preview: {
    ...serving,
    port: VITE_PORT,
    strictPort: true,
  },
});
