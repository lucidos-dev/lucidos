import { cpSync, existsSync, lstatSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

export const BUILD_ID_ENV = 'LUCIDOS_BUILD_WATCH_BUILD_ID';
export const DIST_FOLDER_ENV = 'LUCIDOS_DIST_FOLDER';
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

export function publishDistFolder(appDir, folder, buildId, parts) {
  const staging = resolve(appDir, 'dist.staging');
  if (existsSync(resolve(folder, 'index.html'))) return true;
  if (!existsSync(resolve(staging, 'index.html'))) return false;
  for (const [name, source] of Object.entries(parts)) cpSync(source, resolve(staging, name), { recursive: true });
  writeFileSync(resolve(staging, PUBLISHED_MARKER), `${buildId ?? ''}\n`);
  rmSync(folder, { recursive: true, force: true });
  renameSync(staging, folder);
  return true;
}

export function publishedBuildId(appDir) {
  const live = resolve(appDir, 'dist');
  try {
    const marker = lstatSync(live).isSymbolicLink()
      ? resolve(appDir, '.build-watch/published')
      : resolve(live, PUBLISHED_MARKER);
    return readFileSync(marker, 'utf8').trim() || null;
  } catch {
    return null;
  }
}
