import { build } from 'esbuild';
import { buildAllBootBundles } from './appearanceBoot.build.mjs';
import { buildSseWorkerBundle } from './sseWorker.build.mjs';
import { writePreviewBundles } from './previewBundles.build.mjs';
import { sdkBundleBuildOptions } from './sdkBundle.build.mjs';

await buildAllBootBundles();

await buildSseWorkerBundle();

await writePreviewBundles();

await build(sdkBundleBuildOptions());
