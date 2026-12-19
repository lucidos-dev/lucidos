import { existsSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

export const BUILD_ID_ENV = 'LUCIDOS_BUILD_WATCH_BUILD_ID';
export const PUBLISHED_MARKER = '.published';

export function restoreLastGoodDist(appDir) {
  const live = resolve(appDir, 'dist');
  const prev = resolve(appDir, 'dist.prev');
  if (existsSync(live) || !existsSync(resolve(prev, 'index.html'))) return false;
  renameSync(prev, live);
  return true;
}

export function publishStagedDist(appDir, buildId) {
  const staging = resolve(appDir, 'dist.staging');
  const live = resolve(appDir, 'dist');
  const prev = resolve(appDir, 'dist.prev');
  if (!existsSync(resolve(staging, 'index.html'))) return false;
  if (buildId) writeFileSync(resolve(staging, PUBLISHED_MARKER), `${buildId}\n`);
  restoreLastGoodDist(appDir);
  rmSync(prev, { recursive: true, force: true });
  if (existsSync(live)) renameSync(live, prev);
  renameSync(staging, live);
  rmSync(prev, { recursive: true, force: true });
  return true;
}

export function publishedBuildId(appDir) {
  try {
    return readFileSync(resolve(appDir, 'dist', PUBLISHED_MARKER), 'utf8').trim() || null;
  } catch {
    return null;
  }
}
