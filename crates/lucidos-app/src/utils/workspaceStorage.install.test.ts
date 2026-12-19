import ts from 'typescript';
import { expect, it } from 'vitest';
import entry from '../main.tsx?raw';

it('installs workspace storage before evaluating any other app entry imports', () => {
  const source = ts.createSourceFile('main.tsx', entry, ts.ScriptTarget.Latest, true);
  const firstImport = source.statements.find(ts.isImportDeclaration);
  expect(firstImport?.moduleSpecifier.getText(source)).toMatch(/^['"]\.\/utils\/workspaceStorage\.install['"]$/);
  expect(firstImport?.importClause).toBeUndefined();
});
