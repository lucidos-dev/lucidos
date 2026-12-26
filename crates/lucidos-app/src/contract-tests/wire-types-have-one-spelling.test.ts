
import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
// @ts-expect-error: same
import { join, relative } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';

const SRC = join(fileURLToPath(new URL('.', import.meta.url)), '..');
const GENERATED_DIR = join(SRC, 'generated');
const THREAD_EVENT_WIRE = join(GENERATED_DIR, 'thread-event-wire.ts');
const REST_DIR = join(GENERATED_DIR, 'rest');
const CONTROL_WIRE = join(GENERATED_DIR, 'control.ts');
const SELF = fileURLToPath(import.meta.url);

function isInside(dir: string, file: string): boolean {
  const rel = relative(dir, file);
  return rel !== '' && !rel.startsWith('..');
}

function scanned(file: string): boolean {
  return !isInside(GENERATED_DIR, file) && file !== SELF;
}

function sourceFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((entry: string) => {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) return sourceFiles(path);
    return /\.tsx?$/.test(entry) ? [path] : [];
  });
}

function wireFiles(): string[] {
  const files: string[] = [THREAD_EVENT_WIRE];
  if (existsSync(REST_DIR) && statSync(REST_DIR).isDirectory()) {
    files.push(...sourceFiles(REST_DIR));
  }
  if (existsSync(CONTROL_WIRE) && statSync(CONTROL_WIRE).isFile()) {
    files.push(CONTROL_WIRE);
  }
  return files;
}

const SCANNED = sourceFiles(SRC).filter(scanned);

function generatedTypeNames(): string[] {
  const names = new Set<string>();
  for (const file of wireFiles()) {
    const src = readFileSync(file, 'utf8');
    for (const m of src.matchAll(/^export (?:type|interface) (\w+)[\s={]/gm)) {
      names.add(m[1]);
    }
  }
  return [...names];
}

describe('the wire payload types have exactly one spelling', () => {
  it('no file outside src/generated re-declares a generated type', () => {
    const names = generatedTypeNames();
    expect(names.length).toBeGreaterThan(20);
    const pattern = new RegExp(`^export (?:type|interface) (${names.join('|')})[\\s={]`, 'gm');

    const offenders: string[] = [];
    for (const file of SCANNED) {
      for (const m of readFileSync(file, 'utf8').matchAll(pattern)) {
        offenders.push(`${relative(SRC, file)} declares ${m[1]}`);
      }
    }
    expect(
      offenders,
      'These types are generated from Rust. Re-export them from ' +
        "'generated/' instead of declaring a second copy: " +
        offenders.join('; '),
    ).toEqual([]);
  });

  it('no file re-spells the usage block as an inline object literal', () => {
    const offenders: string[] = [];
    for (const file of SCANNED) {
      const src = readFileSync(file, 'utf8');
      if (/\{[^}]*\binput_tokens: number\b[^}]*\bcache_read_tokens: number\b/.test(src)) {
        offenders.push(relative(SRC, file));
      }
    }
    expect(
      offenders,
      `These files spell the usage block inline instead of using \`ApiUsage\`: ${offenders.join(', ')}`,
    ).toEqual([]);
  });
});
