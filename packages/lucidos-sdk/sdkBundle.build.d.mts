import type { BuildOptions } from 'esbuild';

export function sdkBundleBuildOptions(): BuildOptions & {
  absWorkingDir: string;
  alias: Record<string, string>;
};
