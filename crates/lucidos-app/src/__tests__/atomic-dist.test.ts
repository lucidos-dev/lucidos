import { describe, it, expect, beforeEach, afterEach } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
// @ts-expect-error: same
import { tmpdir } from 'node:os';
// @ts-expect-error: same
import { join } from 'node:path';
// @ts-expect-error: dev tooling, JS with no type declarations
import { PUBLISHED_MARKER, publishDistFolder, publishStagedDist, publishedBuildId, restoreLastGoodDist } from '../../atomic-dist.mjs';

describe('restoring the last good dist/', () => {
  let app: string;

  beforeEach(() => {
    app = mkdtempSync(join(tmpdir(), 'atomic-dist-'));
  });

  afterEach(() => {
    rmSync(app, { recursive: true, force: true });
  });

  function writeIndex(dir: string, text: string) {
    mkdirSync(join(app, dir), { recursive: true });
    writeFileSync(join(app, dir, 'index.html'), text);
  }

  it('moves dist.prev back when a publish died between its renames', () => {
    writeIndex('dist.prev', 'last good');
    expect(restoreLastGoodDist(app)).toBe(true);
    expect(readFileSync(join(app, 'dist', 'index.html'), 'utf8')).toBe('last good');
    expect(existsSync(join(app, 'dist.prev'))).toBe(false);
  });

  it('leaves a live dist/ alone', () => {
    writeIndex('dist', 'live');
    writeIndex('dist.prev', 'older');
    expect(restoreLastGoodDist(app)).toBe(false);
    expect(readFileSync(join(app, 'dist', 'index.html'), 'utf8')).toBe('live');
    expect(existsSync(join(app, 'dist.prev', 'index.html'))).toBe(true);
  });

  it('restores nothing from a dist.prev with no index', () => {
    mkdirSync(join(app, 'dist.prev'));
    expect(restoreLastGoodDist(app)).toBe(false);
    expect(existsSync(join(app, 'dist'))).toBe(false);
  });
});

describe('publishing a staged build', () => {
  let app: string;

  beforeEach(() => {
    app = mkdtempSync(join(tmpdir(), 'atomic-publish-'));
  });

  afterEach(() => {
    rmSync(app, { recursive: true, force: true });
  });

  function writeIndex(dir: string, text: string) {
    mkdirSync(join(app, dir), { recursive: true });
    writeFileSync(join(app, dir, 'index.html'), text);
  }

  it('moves staging into dist/ with the build id it describes', () => {
    writeIndex('dist', 'old');
    writeIndex('dist.staging', 'new');
    expect(publishStagedDist(app, 'b-9')).toBe(true);
    expect(readFileSync(join(app, 'dist', 'index.html'), 'utf8')).toBe('new');
    expect(publishedBuildId(app)).toBe('b-9');
    expect(existsSync(join(app, 'dist.prev'))).toBe(false);
  });

  it('never deletes the only good copy left by a publish killed between its renames', () => {
    writeIndex('dist.prev', 'last good');
    mkdirSync(join(app, 'dist.staging'));
    expect(publishStagedDist(app, 'b-1')).toBe(false);
    expect(readFileSync(join(app, 'dist.prev', 'index.html'), 'utf8')).toBe('last good');

    writeIndex('dist.staging', 'new');
    expect(publishStagedDist(app, 'b-2')).toBe(true);
    expect(readFileSync(join(app, 'dist', 'index.html'), 'utf8')).toBe('new');
  });

  it('publishes nothing, and claims no build id, when staging has no index', () => {
    writeIndex('dist', 'live');
    writeFileSync(join(app, 'dist', PUBLISHED_MARKER), 'b-1\n');
    mkdirSync(join(app, 'dist.staging'));
    expect(publishStagedDist(app, 'b-2')).toBe(false);
    expect(publishedBuildId(app)).toBe('b-1');
  });

  it('moves staging into the folder of its commit, and leaves dist/ alone', () => {
    const folder = join(app, 'c1');
    writeIndex('dist', 'live');
    writeIndex('dist.staging', 'new');
    expect(publishDistFolder(app, folder, 'b-3', {})).toBe(true);
    expect(readFileSync(join(folder, 'index.html'), 'utf8')).toBe('new');
    expect(readFileSync(join(folder, PUBLISHED_MARKER), 'utf8')).toBe('b-3\n');
    expect(readFileSync(join(app, 'dist', 'index.html'), 'utf8')).toBe('live');
  });

  it('publishes the parts of the same commit with it, and nothing without them', () => {
    const folder = join(app, 'c1');
    const parts = { scripts: join(app, 'built') };
    writeIndex('dist.staging', 'new');
    expect(() => publishDistFolder(app, folder, 'b-3', parts)).toThrow();
    expect(existsSync(folder)).toBe(false);
    mkdirSync(join(app, 'built'));
    writeFileSync(join(app, 'built', 'one.js'), 'first');
    expect(publishDistFolder(app, folder, 'b-3', parts)).toBe(true);
    writeFileSync(join(app, 'built', 'one.js'), 'second');
    expect(readFileSync(join(folder, 'scripts', 'one.js'), 'utf8')).toBe('first');
  });

  it('never changes a folder that is already whole', () => {
    writeIndex('c1', 'first');
    writeIndex('dist.staging', 'second');
    expect(publishDistFolder(app, join(app, 'c1'), 'b-4', {})).toBe(true);
    expect(readFileSync(join(app, 'c1', 'index.html'), 'utf8')).toBe('first');
  });

  it('replaces a folder that a dead publish left without an index', () => {
    mkdirSync(join(app, 'c1'));
    writeFileSync(join(app, 'c1', 'part.js'), 'x');
    expect(publishDistFolder(app, join(app, 'c1'), 'b-5', {})).toBe(false);
    writeIndex('dist.staging', 'new');
    expect(publishDistFolder(app, join(app, 'c1'), 'b-5', {})).toBe(true);
    expect(existsSync(join(app, 'c1', 'part.js'))).toBe(false);
  });
});
