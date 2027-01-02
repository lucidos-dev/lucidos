import { expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readdirSync, readFileSync } from 'node:fs';

const splits = new Map<string, string[]>([
  ['api/client/uploadProgress.ts', ["line.indexOf(':')"]],
  ['components/search/searchIndex.ts', ["e.id.indexOf(':')"]],
  ['store/actions/devices.ts', ["callerId.lastIndexOf(':')"]],
  ['store/repoPath.ts', ["encoded.split(':')"]],
  ['store/savedScroll.ts', ["rest.indexOf(':')", "turn.id.lastIndexOf(':')"]],
  ['terminal/hyperlinks.ts', ["oscData.slice(0, separator).split(':')"]],
  ['utils/linkifyPaths.ts', ["href.indexOf(':')"]],
  ['utils/navigationMarks.ts', ["viewKey.split(':', 1)"]],
]);

function* sources(dir: string): Generator<string> {
  for (const entry of readdirSync(new URL(dir, import.meta.url), { withFileTypes: true })) {
    const name: string = entry.name;
    if (entry.isDirectory() && name !== 'generated' && name !== '__tests__') yield* sources(`${dir}${name}/`);
    if (entry.isFile() && /(?<!\.test)\.tsx?$/.test(name)) yield `${dir}${name}`;
  }
}

it('keeps device ids opaque, except the legacy relayedHandOverCandidates recovery', () => {
  const src = '../../../';
  for (const path of sources(src)) {
    const file = path.slice(src.length);
    const source: string = readFileSync(new URL(path, import.meta.url), 'utf8');
    const expected = [...(splits.get(file) ?? [])];
    for (const line of source.split('\n')) {
      const matches = [...line.matchAll(/\.\s*(?:split|indexOf|lastIndexOf)\s*\(\s*(['"`]):\1/g)];
      for (const match of matches) {
        const at = expected.findIndex((site) => line.includes(site) && line.indexOf(site) <= match.index!);
        expect(at, `${file}: ${line.trim()}`).toBeGreaterThanOrEqual(0);
        expected.splice(at, 1);
      }
    }
    expect(expected, file).toEqual([]);
    if (file === 'store/actions/devices.ts') {
      expect(source).toMatch(/function relayedHandOverCandidates\([^\n]*\n(?:[^{}]*\n)?[^\n]*callerId\.lastIndexOf\(':'\)/);
    }
    expect(source, file).not.toContain('describeDeviceUserAgent');
  }
});
