import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { fileURLToPath } from 'node:url';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { dirname, resolve } from 'node:path';
import {
  ALLOWED_IMAGE_MIMES,
  AVIF_BRANDS,
  HEIC_BRANDS,
  UNSUPPORTED_IMAGE_FORMATS,
  describeUnsupportedImage,
} from './imageBytes';

const here = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(here, '../../../..');
const STORE_BLOBS_RS = 'crates/lucidos-store/src/core/blobs.rs';

const storeSource: string = readFileSync(resolve(REPO_ROOT, STORE_BLOBS_RS), 'utf8');

function arrayBody(name: string): string {
  const decl = storeSource.indexOf(`const ${name}:`);
  expect(decl, `${name} not found in ${STORE_BLOBS_RS}`).toBeGreaterThan(-1);
  const start = storeSource.indexOf('=', decl);
  const end = storeSource.indexOf(';', start);
  return storeSource.slice(start, end);
}

function pairTable(name: string): [string, string][] {
  return [...arrayBody(name).matchAll(/\("([^"]+)",\s*"([^"]+)"\)/g)].map((m) => [m[1], m[2]]);
}

function isoBrands(name: string): string[] {
  return [...arrayBody(name).matchAll(/b"([a-z0-9]{4})"/g)].map((m) => m[1]);
}

describe('the client accepts exactly what the engine stores', () => {
  it('mirrors ALLOWED_IMAGE_MIME_EXT', () => {
    const rust = pairTable('ALLOWED_IMAGE_MIME_EXT').map(([mime]) => mime);
    expect(rust.length).toBeGreaterThan(0);
    expect([...rust].sort()).toEqual([...ALLOWED_IMAGE_MIMES].sort());
  });

  it.each([
    ['HEIC_BRANDS', HEIC_BRANDS],
    ['AVIF_BRANDS', AVIF_BRANDS],
  ] as const)('mirrors %s', (name, brands) => {
    const rust = isoBrands(name);
    expect(rust.length).toBeGreaterThan(0);
    expect(rust.sort()).toEqual([...brands].sort());
  });
});

describe('both gates name a refused format the same way', () => {
  it('mirrors UNSUPPORTED_IMAGE_FORMATS, id and label', () => {
    const rust = pairTable('UNSUPPORTED_IMAGE_FORMATS');
    const ours = UNSUPPORTED_IMAGE_FORMATS.map((f) => [f.id, f.label]);
    expect([...rust].sort()).toEqual([...ours].sort());
  });

  it('names nothing the engine actually accepts', () => {
    const accepted = new Set(ALLOWED_IMAGE_MIMES.map((m) => m.replace('image/', '').toUpperCase()));
    for (const { id } of UNSUPPORTED_IMAGE_FORMATS) {
      expect(accepted.has(id)).toBe(false);
    }
  });
});

describe('both gates read the same amount of an SVG', () => {
  const declared = /const SVG_SNIFF_LIMIT:\s*usize\s*=\s*(\d+);/.exec(storeSource);
  const limit = Number(declared?.[1]);

  function svgAt(offset: number): Uint8Array {
    const head = '<?xml version="1.0"?>';
    const text = head + ' '.repeat(offset - head.length) + '<svg xmlns="http://x"/>';
    return Uint8Array.from(text, (ch) => ch.charCodeAt(0));
  }

  it('reads a limit out of the Rust source', () => {
    expect(declared, `SVG_SNIFF_LIMIT not found in ${STORE_BLOBS_RS}`).not.toBeNull();
    expect(limit).toBeGreaterThan(0);
  });

  it('sees an SVG whose root element ends on the last byte it reads', () => {
    expect(describeUnsupportedImage(svgAt(limit - 4))).toBe('SVG');
  });

  it('misses one that starts a byte later, as the engine does', () => {
    expect(describeUnsupportedImage(svgAt(limit - 3))).toBeNull();
  });
});
