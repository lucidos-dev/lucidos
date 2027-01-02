import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, relative, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';

import { focusRingWidthRem, styleSheetPaths } from './css-rule-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const stylesDir: string = resolve(here, '..');
const iframeCssPath: string = resolve(stylesDir, '../../../lucidos-api/src/api/sdk_iframe.css');
const read = (path: string): string => readFileSync(path, 'utf-8');

const width = focusRingWidthRem(read(resolve(stylesDir, 'global/base.css')));

describe('the focus ring width', () => {
  it('is the band of every --focus-ring definition', () => {
    const sheets = [...styleSheetPaths(stylesDir), iframeCssPath];
    let found = 0;
    for (const path of sheets) {
      for (const m of read(path).matchAll(/^\s*--focus-ring:\s*([^;]+);/gm)) {
        found++;
        const where = `${relative(stylesDir, path)}: --focus-ring: ${m[1]}`;
        const band = /^0 0 0 round\(nearest,\s*([\d.]+)rem,\s*1px\)(?=\s|$)/.exec(m[1].trim());
        expect(band, `${where} is not a 0 0 0 round(nearest, <rem>, 1px) band`).not.toBeNull();
        expect(parseFloat(band![1]), where).toBe(width);
      }
    }
    expect(found, 'no --focus-ring definitions found').toBeGreaterThan(1);
  });

  it('reaches app frames with the same value', () => {
    expect(focusRingWidthRem(read(iframeCssPath))).toBe(width);
  });
});
