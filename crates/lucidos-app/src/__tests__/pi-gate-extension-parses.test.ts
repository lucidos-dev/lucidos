import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
import ts from 'typescript';

const here = dirname(fileURLToPath(import.meta.url));
const EXTENSION = resolve(here, '../../../lucidos-runtime/src/runtime/pi_gate_extension.ts');

describe('the pi gate extension', () => {
  const source: string = readFileSync(EXTENSION, 'utf8');

  it('parses, since no build step reads a file the engine embeds', () => {
    const { diagnostics } = ts.transpileModule(source, {
      fileName: EXTENSION,
      reportDiagnostics: true,
      compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext },
    });
    const messages = (diagnostics ?? []).map((d) => ts.flattenDiagnosticMessageText(d.messageText, '\n'));
    expect(messages).toEqual([]);
  });

  it('imports only what pi provides to an extension', () => {
    const file = ts.createSourceFile(EXTENSION, source, ts.ScriptTarget.Latest, true);
    const imports = file.statements
      .filter(ts.isImportDeclaration)
      .map((statement) => (statement.moduleSpecifier as ts.StringLiteral).text);
    expect(imports).toEqual(['node:child_process', 'typebox']);
  });
});
