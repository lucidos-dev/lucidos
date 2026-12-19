import { it, expect } from 'vitest';
import ts from 'typescript';
import component from './NotificationDetailInline.tsx?raw';

it('routes store signal writes through actions rather than assigning to imported signals', () => {
  const source = ts.createSourceFile('NotificationDetailInline.tsx', component, ts.ScriptTarget.Latest, true);
  const bindings = new Set<string>();
  const namespaces = new Set<string>();
  for (const statement of source.statements) {
    if (!ts.isImportDeclaration(statement) || !ts.isStringLiteral(statement.moduleSpecifier)
      || !/^(?:\.\.\/)+store(?:\/|$)/.test(statement.moduleSpecifier.text)) continue;
    const clause = statement.importClause;
    if (clause?.name) bindings.add(clause.name.text);
    const names = clause?.namedBindings;
    if (names && ts.isNamedImports(names)) {
      for (const element of names.elements) bindings.add(element.name.text);
    } else if (names && ts.isNamespaceImport(names)) {
      namespaces.add(names.name.text);
    }
  }
  expect(bindings).toContain('viewingNotification');

  const writes: string[] = [];
  function recordWrite(target: ts.Node) {
    if (!ts.isPropertyAccessExpression(target) || target.name.text !== 'value') return;
    const direct = ts.isIdentifier(target.expression) && bindings.has(target.expression.text);
    const viaNamespace = ts.isPropertyAccessExpression(target.expression)
      && ts.isIdentifier(target.expression.expression)
      && namespaces.has(target.expression.expression.text);
    if (direct || viaNamespace) writes.push(target.getText(source));
  }
  function visit(node: ts.Node) {
    if (ts.isBinaryExpression(node) && node.operatorToken.kind >= ts.SyntaxKind.FirstAssignment
      && node.operatorToken.kind <= ts.SyntaxKind.LastAssignment) recordWrite(node.left);
    if ((ts.isPrefixUnaryExpression(node) || ts.isPostfixUnaryExpression(node))
      && (node.operator === ts.SyntaxKind.PlusPlusToken || node.operator === ts.SyntaxKind.MinusMinusToken)) {
      recordWrite(node.operand);
    }
    ts.forEachChild(node, visit);
  }
  visit(source);
  expect(writes).toEqual([]);
});
