import ts from 'typescript';
import { expect, it } from 'vitest';

function discardedRequests(program: ts.Program) {
  const checker = program.getTypeChecker();
  const violations = new Set<string>();
  const inspected = new Set<ts.Node>();

  function inspect(fn: ts.Signature['declaration'], depth: number) {
    if (!fn || !ts.isFunctionLike(fn) || !('body' in fn) || !fn.body || inspected.has(fn.body)) return;
    inspected.add(fn.body);
    if (ts.isBlock(fn.body) && fn.body.statements.some(statement =>
      ts.isExpressionStatement(statement) && ts.isCallExpression(statement.expression)
      && ['dismissToast', 'removeToast', 'setActiveMenu', 'setFocusedThread'].includes(statement.expression.expression.getText()),
    )) return;
    function walk(node: ts.Node) {
      if (ts.isFunctionLike(node)) return;
      if (ts.isCallExpression(node)) {
        const type = checker.getTypeAtLocation(node);
        const promise = (type.isUnion() ? type.types : [type]).some(t => t.getProperty('then'));
        if (promise && (ts.isVoidExpression(node.parent) || ts.isExpressionStatement(node.parent))) {
          const source = node.getSourceFile();
          violations.add(`${source.fileName}:${source.getLineAndCharacterOfPosition(node.getStart()).line + 1}: ${node.expression.getText()}`);
        }
        if (!promise && depth && ts.isIdentifier(node.expression)) {
          inspect(checker.getResolvedSignature(node)?.declaration, depth - 1);
        }
      }
      ts.forEachChild(node, walk);
    }
    walk(fn.body);
  }

  function inspectClick(declaration: ts.Declaration) {
    if (ts.isMethodDeclaration(declaration)) inspect(declaration, 1);
    if (!ts.isPropertyAssignment(declaration) && !ts.isShorthandPropertyAssignment(declaration)) return;
    const callback = ts.isPropertyAssignment(declaration) ? declaration.initializer : declaration.name;
    for (const signature of checker.getTypeAtLocation(callback).getCallSignatures()) inspect(signature.declaration, 1);
  }

  function check(node: ts.Node) {
    if (ts.isObjectLiteralExpression(node) && node.properties.some(p => p.name?.getText() === 'onClick')) {
      const target = checker.getContextualType(node)?.getNonNullableType();
      const isDialog = ts.isPropertyAssignment(node.parent) && node.parent.name.getText() === 'extraAction';
      if (!isDialog && target?.symbol?.name === 'ToastAction') {
        for (const prop of node.properties) if (prop.name?.getText() === 'onClick') inspectClick(prop);
      }
    }
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === 'showToast' && node.arguments[2]) {
      const opts = node.arguments[2];
      const options = checker.getTypeAtLocation(opts);
      for (const slot of ['action', 'secondaryAction', 'onClick']) {
        const property = options.getProperty(slot);
        if (!property) continue;
        const value = checker.getNonNullableType(checker.getTypeOfSymbolAtLocation(property, opts));
        const click = slot === 'onClick' ? property : value.getProperty('onClick');
        if (!click) continue;
        for (const declaration of click.declarations ?? []) inspectClick(declaration);
      }
    }
    ts.forEachChild(node, check);
  }
  for (const source of program.getSourceFiles()) {
    if (!source.isDeclarationFile && /showToast|ToastAction/.test(source.text)) check(source);
  }
  return [...violations];
}

it('rejects both a detached toast request and a promise lost inside a helper', () => {
  const file = 'fixture.ts';
  const options = { noLib: true, types: [] };
  const host = ts.createCompilerHost(options);
  host.getSourceFile = name => name === file ? ts.createSourceFile(file, `
    declare function request(): { then(): void };
    interface ToastAction { onClick: () => void }
    const typed: ToastAction = { onClick: () => void request() };
    function copy() { request(); }
    showToast('', 'info', { action: { onClick: () => { void request(); } } });
    showToast('', 'info', { secondaryAction: { onClick: () => copy() } });
    showToast('', 'info', { action: { onClick: () => request() } });
  `, ts.ScriptTarget.Latest, true) : undefined;
  expect(discardedRequests(ts.createProgram([file], options, host))).toHaveLength(3);
});

it('returns toast requests to the shared controls', () => {
  const root = decodeURIComponent(new URL('../../../', import.meta.url).pathname);
  const config = ts.readConfigFile(`${root}tsconfig.json`, ts.sys.readFile);
  expect(config.error).toBeUndefined();
  const { fileNames, options } = ts.parseJsonConfigFileContent(config.config, ts.sys, root);
  const sources = fileNames.filter(path => !path.includes('.test.') && !path.includes('/__tests__/'));
  expect(sources.some(path => path.endsWith('/actions/engine-update.ts'))).toBe(true);
  expect(discardedRequests(ts.createProgram(sources, { ...options, types: [] }))).toEqual([]);
}, 30_000);
