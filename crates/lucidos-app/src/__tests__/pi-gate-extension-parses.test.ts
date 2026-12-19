import { describe, expect, it, vi } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
import ts from 'typescript';

vi.mock('typebox', () => ({
  Type: {
    Object: () => ({}),
    String: () => ({}),
    Optional: () => ({}),
    Array: () => ({}),
    Union: () => ({}),
    Boolean: () => ({}),
    Record: () => ({}),
    Unknown: () => ({}),
  },
}));

const here = dirname(fileURLToPath(import.meta.url));
const EXTENSION = resolve(here, '../../../lucidos-agent-pi/src/pi_gate_extension.ts');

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

  it('prunes older images in the context hook once total image bytes exceed the budget', async () => {
    const handlers = new Map<string, (event: unknown, ctx?: unknown) => unknown>();
    const fakePi = {
      on: (name: string, fn: (event: unknown, ctx?: unknown) => unknown) => handlers.set(name, fn),
      registerTool: () => {},
      registerCommand: () => {},
    };
    const extensionPath: string = EXTENSION;
    const mod = (await import(extensionPath)) as { default: (pi: unknown) => void };
    mod.default(fakePi);

    const onContext = handlers.get('context');
    expect(onContext).toBeTypeOf('function');

    const img = (fill: string, len: number) => ({
      type: 'image',
      mimeType: 'image/png',
      data: fill.repeat(len),
    });

    const underBudget = [
      { role: 'user', content: [{ type: 'text', text: 'hi' }, img('a', 500_000)] },
      { role: 'toolResult', toolName: 'read', content: [img('b', 1_000_000)] },
    ];
    expect(onContext!({ messages: underBudget })).toBeUndefined();

    const overBudget = [
      { role: 'user', content: [{ type: 'text', text: 'check' }, img('u', 44_000)] },
      { role: 'toolResult', toolName: 'read', content: [{ type: 'text', text: 'a.png' }, img('1', 1_200_000)] },
      { role: 'toolResult', toolName: 'read', content: [{ type: 'text', text: 'b.png' }, img('2', 1_200_000)] },
      { role: 'toolResult', toolName: 'read', content: [{ type: 'text', text: 'c.png' }, img('3', 1_200_000)] },
      { role: 'toolResult', toolName: 'read', content: [{ type: 'text', text: 'd.png' }, img('4', 1_200_000)] },
    ];
    const result = onContext!({ messages: overBudget }) as {
      messages: Array<{ content: Array<{ type: string; text?: string; data?: string }> }>;
    };
    expect(result).toBeDefined();
    expect(result.messages[4].content[1].type).toBe('image');
    expect(result.messages[3].content[1].type).toBe('image');
    expect(result.messages[2].content[1].type).toBe('text');
    expect(result.messages[2].content[1].text).toContain('Earlier image omitted');
    expect(result.messages[1].content[1].type).toBe('text');
    expect(result.messages[1].content[1].text).toContain('Earlier image omitted');
    expect(result.messages[0].content[1].type).toBe('image');

    const singleLargeWithinLimit = [{ role: 'user', content: [img('l', 4_000_000)] }];
    expect(onContext!({ messages: singleLargeWithinLimit })).toBeUndefined();

    const singleHuge = [{ role: 'toolResult', toolName: 'read', content: [img('x', 4_600_000)] }];
    const hugeResult = onContext!({ messages: singleHuge }) as {
      messages: Array<{ content: Array<{ type: string; text?: string }> }>;
    };
    expect(hugeResult.messages[0].content[0].type).toBe('text');
    expect(hugeResult.messages[0].content[0].text).toContain('exceeds the request size limit');
    expect(hugeResult.messages[0].content[0].text).not.toContain('re-read');
  });
});
