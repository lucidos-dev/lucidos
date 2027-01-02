import { describe, expect, it, vi } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
import ts from 'typescript';

type Schema = {
  type?: 'object' | 'array' | 'string' | 'boolean';
  description?: string;
  properties?: Record<string, Schema>;
  required?: string[];
  additionalProperties?: boolean;
  items?: Schema;
  anyOf?: Schema[];
};

vi.mock('typebox', () => {
  const optional = Symbol('optional');
  return {
    Type: {
      Object: (properties: Record<string, Schema>, options?: Partial<Schema>) => {
        const required = Object.keys(properties).filter((key) => !(optional in properties[key]));
        return { ...options, type: 'object', properties, ...(required.length ? { required } : {}) };
      },
      String: (options?: Partial<Schema>) => ({ ...options, type: 'string' }),
      Optional: (schema: Schema) => ({ ...schema, [optional]: true }),
      Array: (items: Schema, options?: Partial<Schema>) => ({ ...options, type: 'array', items }),
      Union: (anyOf: Schema[]) => ({ anyOf }),
      Boolean: (options?: Partial<Schema>) => ({ ...options, type: 'boolean' }),
      Unsafe: (schema: Schema) => schema,
    },
  };
});

const here = dirname(fileURLToPath(import.meta.url));
const EXTENSION = resolve(here, '../../../lucidos-agent-pi/src/pi_gate_extension.ts');

type Tool = {
  name: string;
  description: string;
  promptSnippet: string;
  parameters: Schema;
  execute(id: string, params: unknown, signal?: AbortSignal): Promise<{
    content: { type: string; text: string }[];
    isError: boolean;
  }>;
};

async function loadExtension() {
  const handlers = new Map<string, (event: unknown, ctx?: unknown) => unknown>();
  const tools = new Map<string, Tool>();
  const extensionPath: string = EXTENSION;
  const mod = (await import(extensionPath)) as { default: (pi: unknown) => void };
  mod.default({
    on: (name: string, fn: (event: unknown, ctx?: unknown) => unknown) => handlers.set(name, fn),
    registerTool: (tool: Tool) => tools.set(tool.name, tool),
    registerCommand: () => {},
  });
  return { handlers, tools };
}

function accepts(schema: Schema, input: unknown): boolean {
  if (schema.anyOf) return schema.anyOf.some((branch) => accepts(branch, input));
  switch (schema.type) {
    case 'object': {
      if (input === null || typeof input !== 'object' || Array.isArray(input)) return false;
      return (schema.required ?? []).every((key) => Object.prototype.hasOwnProperty.call(input, key)) &&
        Object.entries(input).every(([key, value]) => {
          const property = schema.properties?.[key];
          return property ? accepts(property, value) : schema.additionalProperties !== false;
        });
    }
    case 'array':
      return Array.isArray(input) && input.every((item) => accepts(schema.items!, item));
    case 'string':
    case 'boolean':
      return typeof input === schema.type;
    default:
      return true;
  }
}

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

  it('advertises a compact question schema without emits while accepting extra option metadata', async () => {
    const { tools } = await loadExtension();
    const { description, promptSnippet, parameters } = tools.get('ask_user_question')!;
    const advertised = JSON.stringify({ description, promptSnippet, parameters });
    expect(new TextEncoder().encode(advertised).length).toBeLessThan(950);
    expect(advertised).not.toContain('emits');
    const options = parameters.properties!.options;
    expect(options.description).toContain('Never include an "Other"');
    const option = options.items!.anyOf!.find((branch) => branch.type === 'object')!;
    expect(option.additionalProperties).toBe(true);
    expect(option.required).toEqual(['label']);
    expect(option.properties?.description.description).toContain('![label](app:<id>?params={...})');
    expect(accepts(parameters, { question: 'Approve?', options: [{ emits: {} }] })).toBe(false);
    expect(accepts(parameters, { question: 'Approve?', options: [{ label: 'Skip', quiet: 'yes' }] })).toBe(false);
  });

  it('forwards schema-accepted option emits through execute to the gate without rewriting it', async () => {
    vi.stubEnv('LUCIDOS_PI_GATE_COMMAND', JSON.stringify([
      'node', '-e',
      'const input = require("node:fs").readFileSync(0, "utf8"); console.log(JSON.stringify({ text: input }));',
    ]));
    try {
      const { tools } = await loadExtension();
      const tool = tools.get('ask_user_question')!;
      const emits = { event_type: 'RepositoryDecisionRecorded', payload: { decision: 'approve' } };
      const input = { question: 'Approve?', options: [{ label: 'Approve', emits }, 'Decline'] };
      expect(accepts(tool.parameters, input)).toBe(true);
      const result = await tool.execute('question-1', input);
      expect(result.isError).toBe(false);
      expect(JSON.parse(result.content[0].text)).toEqual({ kind: 'question', toolCallId: 'question-1', input });
    } finally {
      vi.unstubAllEnvs();
    }
  });

  it('adds the note of the gate to a refused write, and keeps every other result', async () => {
    vi.stubEnv('LUCIDOS_READ_ONLY_WORKSPACES', '/w/other');
    vi.stubEnv('LUCIDOS_PI_GATE_COMMAND', JSON.stringify([
      'node', '-e',
      'const input = require("node:fs").readFileSync(0, "utf8"); console.log(JSON.stringify({ note: input }));',
    ]));
    try {
      const { handlers } = await loadExtension();
      const onResult = handlers.get('tool_result')!;
      const text = "rm: cannot remove '/w/other/data': Permission denied";
      const content = [{ type: 'text', text }];
      const patch = (await onResult({ content, isError: true })) as { content: { text: string }[] };
      expect(patch.content[0]).toEqual(content[0]);
      expect(JSON.parse(patch.content[1].text)).toEqual({ kind: 'tool_result', text });
      expect(await onResult({ content: [{ type: 'text', text: 'ok' }] })).toBeUndefined();
      vi.stubEnv('LUCIDOS_READ_ONLY_WORKSPACES', '');
      expect(await onResult({ content })).toBeUndefined();
    } finally {
      vi.unstubAllEnvs();
    }
  });

  it('prunes older images in the context hook once total image bytes exceed the budget', async () => {
    const { handlers } = await loadExtension();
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
