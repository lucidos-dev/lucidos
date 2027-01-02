import { expect, it } from 'vitest';
import ts from 'typescript';
import source from '../transcriptScrolls.ts?raw';
import { chainTo, srcPath, staticGraph } from '../../../__tests__/staticImportGraph';

it('keeps the transcript geometry helper free of imports', () => {
  const file = ts.createSourceFile('transcriptScrolls.ts', source, ts.ScriptTarget.Latest, true);
  const dependencies: string[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isImportDeclaration(node) || ts.isImportEqualsDeclaration(node) ||
      (ts.isExportDeclaration(node) && node.moduleSpecifier) ||
      (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword)) {
      dependencies.push(node.getText(file));
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  expect(dependencies).toEqual([]);
});

it('keeps the scroll engine independent of the store entry point', () => {
  const scroll = staticGraph(srcPath('components/chat/scrollState.ts'));
  const log = srcPath('utils/clientLog.ts');
  const store = srcPath('store/store.ts');
  expect(scroll.has(log)).toBe(true);
  expect(scroll.has(store), chainTo(scroll, store)).toBe(false);
});

it('keeps the message route panel out of the shell that displays turn origins', () => {
  const shell = staticGraph(srcPath('App.tsx'));
  const panel = srcPath('components/chat/MessageRoutePanel.tsx');
  expect(shell.has(srcPath('components/chat/messageOrigin.ts'))).toBe(true);
  expect(shell.has(panel), chainTo(shell, panel)).toBe(false);
});
