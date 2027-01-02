import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';

const root = process.argv[2];
const SRC = 'crates/lucidos-app/src/';
const LISTS = ['scripts/workspace-state/store.txt', 'scripts/workspace-state/rest.txt'];
const ts = createRequire(join(root, 'package.json'))('typescript');

// INVARIANT: These modules define the names that every other file must use.
const DEFINES_THE_NAMES = new Set(['store/workspaceRun.ts', 'store/workspaceState.ts', 'utils/basePath.ts'].map((f) => SRC + f));
// INVARIANT: The entry module runs once per page, so its own statements are page setup.
const ENTRY = `${SRC}main.tsx`;
const DATABASE_OPENER = `${SRC}store/deviceDatabase.ts`;
const NOT_SHIPPED = /\.test\.tsx?$|\.d\.ts$|\/(generated|contract-tests|__tests__)\/|\/test-[\w-]+\.ts$/;

const LIVE = new Set(['API', 'BASE_PATH', 'WORKSPACE_ID', 'REMOTE_GATEWAY']);
const MARKERS = new Set([
  'workspaceSignal', 'workspaceState', 'workspaceMap', 'workspaceSet', 'workspaceReset', 'workspaceEffect', 'workspaceOwned',
  'pageSignal', 'pageState', 'pageOwned', 'pageEffect', 'pageSetup',
]);
const STATELESS_CALLS = new Set([
  'computed', 'createContext', 'memo', 'lazyComponent', 'lazyModule', 'Number', 'String', 'Boolean', 'parseFloat', 'parseInt',
]);
const STATELESS_OWNERS = new Set(['Object', 'Array', 'Math', 'Number', 'String', 'Symbol', 'JSON', 'Uint32Array', 'Uint8Array']);
const VALUE_METHODS = new Set([
  'map', 'filter', 'flatMap', 'join', 'slice', 'split', 'concat', 'sort', 'test', 'replace', 'trim', 'toLowerCase',
  'toUpperCase', 'entries', 'keys', 'values', 'find', 'some', 'every', 'includes', 'reduce', 'flat', 'repeat',
]);
const COLLECTIONS = new Set(['Map', 'Set', 'WeakMap', 'WeakSet']);
const STATELESS_NEW = new Set(['RegExp', 'URL', 'Error', 'TextEncoder', 'TextDecoder', 'Uint8Array', 'Uint32Array', 'Float32Array']);
const MUTATORS = new Set([
  'set', 'add', 'delete', 'clear', 'push', 'pop', 'shift', 'unshift', 'splice', 'fill', 'reverse', 'sort', 'copyWithin',
]);
const TIMERS = new Map([['setTimeout', 'runTimeout or pageTimeout'], ['setInterval', 'runInterval or pageInterval']]);
const STREAMS = new Set(['EventSource', 'WebSocket', 'BroadcastChannel', 'Worker', 'SharedWorker', 'XMLHttpRequest', 'FileReader']);
const WAITS = new Set(['inRun', 'pageWait']);
const BODY_READS = new Set(['arrayBuffer', 'blob', 'text']);

function bare(node) {
  let inner = node;
  while (ts.isAsExpression(inner) || ts.isSatisfiesExpression(inner) || ts.isParenthesizedExpression(inner) || ts.isNonNullExpression(inner)) {
    inner = inner.expression;
  }
  return inner;
}

const isFunction = (node) => ts.isFunctionLike(node) || ts.isClassDeclaration(node) || ts.isClassExpression(node);

function calleeName(call) {
  const callee = bare(call.expression);
  if (ts.isIdentifier(callee)) return callee.text;
  if (ts.isPropertyAccessExpression(callee)) return callee.name.text;
  return '';
}

function isCallOf(node, names) {
  return node !== undefined && ts.isCallExpression(node) && ts.isIdentifier(bare(node.expression)) && names.has(bare(node.expression).text);
}

function parentPast(node) {
  let up = node.parent;
  while (up && (ts.isAsExpression(up) || ts.isParenthesizedExpression(up) || ts.isNonNullExpression(up))) up = up.parent;
  return up;
}

function rootName(node) {
  let inner = bare(node);
  while (ts.isPropertyAccessExpression(inner) || ts.isElementAccessExpression(inner)) inner = bare(inner.expression);
  return ts.isIdentifier(inner) ? inner.text : null;
}

function mutatedNames(source) {
  const names = new Set();
  const note = (target) => {
    const name = rootName(target);
    if (name) names.add(name);
  };
  const visit = (node) => {
    if (ts.isBinaryExpression(node) && node.operatorToken.kind >= ts.SyntaxKind.FirstAssignment
      && node.operatorToken.kind <= ts.SyntaxKind.LastAssignment && !ts.isIdentifier(bare(node.left))) note(node.left);
    if (ts.isDeleteExpression(node)) note(node.expression);
    if ((ts.isPrefixUnaryExpression(node) || ts.isPostfixUnaryExpression(node)) && !ts.isIdentifier(bare(node.operand))) note(node.operand);
    if (ts.isCallExpression(node)) {
      const callee = bare(node.expression);
      if (ts.isPropertyAccessExpression(callee) && MUTATORS.has(callee.name.text)) note(callee.expression);
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  return names;
}

const AMBIENT = new Set([
  'localStorage', 'sessionStorage', 'document', 'window', 'navigator', 'globalThis', 'location', 'signal', 'effect', 'Date', ...LIVE,
]);

function localFunctions(source) {
  const functions = new Map();
  for (const statement of source.statements) {
    if (ts.isFunctionDeclaration(statement) && statement.name) functions.set(statement.name.text, statement);
    if (!ts.isVariableStatement(statement)) continue;
    for (const { name, initializer } of statement.declarationList.declarations) {
      const value = initializer && bare(initializer);
      if (value && ts.isIdentifier(name) && (ts.isArrowFunction(value) || ts.isFunctionExpression(value))) functions.set(name.text, value);
    }
  }
  return functions;
}

function computesOnly(fn, functions, seen = new Set()) {
  if (seen.has(fn)) return true;
  seen.add(fn);
  let only = true;
  let keepsVariable = false;
  let returnsFunction = false;
  const visit = (node) => {
    if (!only) return;
    if (ts.isIdentifier(node) && AMBIENT.has(node.text) && !(ts.isPropertyAccessExpression(node.parent) && node.parent.name === node)) only = false;
    if (ts.isNewExpression(node) && !STATELESS_NEW.has(node.expression.getText())) only = false;
    if (ts.isVariableDeclarationList(node) && !(node.flags & ts.NodeFlags.Const)) keepsVariable = true;
    if (node !== fn && ts.isFunctionLike(node)) returnsFunction = true;
    if (ts.isCallExpression(node)) {
      const callee = bare(node.expression);
      const name = calleeName(node);
      if (ts.isIdentifier(callee)) {
        const local = functions.get(name);
        if (!STATELESS_CALLS.has(name) && !(local && computesOnly(local, functions, seen))) only = false;
      } else if (!VALUE_METHODS.has(name) && !MUTATORS.has(name) && !STATELESS_OWNERS.has(rootName(callee) ?? '')) only = false;
    }
    ts.forEachChild(node, visit);
  };
  visit(fn);
  return only && !(keepsVariable && returnsFunction);
}

function inspect(file) {
  const text = readFileSync(join(root, file), 'utf8');
  const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, file.endsWith('x') ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
  const found = [];
  const report = (node, why) => {
    const { line } = source.getLineAndCharacterOfPosition(node.getStart(source));
    found.push({ line: line + 1, why });
  };
  const mutated = mutatedNames(source);
  const functions = localFunctions(source);
  const entry = file === ENTRY;
  const resetNames = new Set();
  for (const statement of source.statements) {
    if (!ts.isExpressionStatement(statement) || !isCallOf(bare(statement.expression), new Set(['workspaceReset']))) continue;
    const visit = (node) => {
      if (ts.isBinaryExpression(node) && ts.isIdentifier(node.left)) resetNames.add(node.left.text);
      ts.forEachChild(node, visit);
    };
    visit(statement);
  }

  const atLoad = (node) => {
    const inner = bare(node);
    if (isFunction(inner)) return;
    if (isCallOf(inner, MARKERS)) return;
    if (ts.isIdentifier(inner) && LIVE.has(inner.text)) {
      report(inner, `reads ${inner.text} once at load: make it a function, or read its HOME_ name`);
      return;
    }
    if (ts.isPropertyAccessExpression(inner)) {
      atLoad(inner.expression);
      return;
    }
    if (ts.isCallExpression(inner)) {
      const callee = bare(inner.expression);
      const name = calleeName(inner);
      const owner = ts.isPropertyAccessExpression(callee) ? bare(callee.expression) : null;
      const stateless = owner === null
        ? STATELESS_CALLS.has(name) || (functions.has(name) && computesOnly(functions.get(name), functions))
        : VALUE_METHODS.has(name) || (ts.isIdentifier(owner) && STATELESS_OWNERS.has(owner.text));
      if (name === 'signal' && owner === null) report(inner, 'is a signal: use workspaceSignal or pageSignal');
      else if (name === 'effect' && owner === null) report(inner, 'is an effect: use workspaceEffect or pageEffect');
      else if (!stateless && !entry) report(inner, `calls ${callee.getText(source).slice(0, 40)} at load: wrap it in workspaceOwned, pageOwned or pageSetup`);
      if (owner) atLoad(owner);
      inner.arguments.forEach(atLoad);
      return;
    }
    if (ts.isNewExpression(inner)) {
      const name = inner.expression.getText(source);
      if (!COLLECTIONS.has(name) && !STATELESS_NEW.has(name) && !name.startsWith('Intl.') && !STREAMS.has(name)) {
        report(inner, `makes a ${name} at load: use workspaceState, or pageOwned`);
      }
      inner.arguments?.forEach(atLoad);
      return;
    }
    ts.forEachChild(inner, atLoad);
  };

  const declaresState = (declaration, exported) => {
    const { initializer, name } = declaration;
    if (!initializer || !ts.isIdentifier(name)) return;
    const value = bare(initializer);
    const readonly = /^(Readonly(Map|Set|Array)?\b|readonly\b)/.test(declaration.type?.getText(source) ?? '');
    const collection = ts.isNewExpression(value) && COLLECTIONS.has(value.expression.getText(source));
    const weak = collection && value.expression.getText(source).startsWith('Weak');
    const empty = (collection && !value.arguments?.length)
      || (ts.isArrayLiteralExpression(value) && value.elements.length === 0)
      || (ts.isObjectLiteralExpression(value) && value.properties.length === 0);
    const literal = collection || ts.isArrayLiteralExpression(value) || ts.isObjectLiteralExpression(value);
    if (!literal) return;
    if (weak || mutated.has(name.text) || (!readonly && (empty || (collection && exported)))) {
      report(declaration, `keeps state in ${name.text}: use workspaceMap, workspaceSet, workspaceState, or pageOwned`);
    }
  };

  for (const statement of source.statements) {
    if (ts.isVariableStatement(statement)) {
      const constant = (statement.declarationList.flags & ts.NodeFlags.Const) !== 0;
      const exported = statement.modifiers?.some((m) => m.kind === ts.SyntaxKind.ExportKeyword) ?? false;
      for (const declaration of statement.declarationList.declarations) {
        if (!constant) {
          if (!exported || !resetNames.has(declaration.name.getText(source))) {
            report(declaration, `is a module variable, ${declaration.name.getText(source)}: use workspaceState or pageState`);
          }
        } else {
          declaresState(declaration, exported);
          if (declaration.initializer) atLoad(declaration.initializer);
        }
      }
    } else if (ts.isExpressionStatement(statement) || ts.isIfStatement(statement) || ts.isForOfStatement(statement) || ts.isTryStatement(statement)) {
      const visit = (node) => {
        if (isFunction(node)) return;
        if (ts.isExpressionStatement(node)) atLoad(node.expression);
        else ts.forEachChild(node, visit);
      };
      visit(statement);
    }
  }

  const anywhere = (node) => {
    if (ts.isCallExpression(node)) {
      const callee = bare(node.expression);
      const name = calleeName(node);
      const owner = ts.isPropertyAccessExpression(callee) ? callee.expression.getText(source) : null;
      const onPage = owner === null || owner === 'window' || owner === 'globalThis';
      if (callee.kind === ts.SyntaxKind.ImportKeyword) {
        const up = parentPast(node);
        const thenOwner = up && ts.isPropertyAccessExpression(up) ? parentPast(up.parent) : up;
        const loader = up && ts.isArrowFunction(up) ? up : thenOwner && ts.isArrowFunction(thenOwner) ? thenOwner : null;
        const loads = loader && isCallOf(parentPast(loader), new Set(['lazyComponent', 'lazyModule']));
        if (!loads && !isCallOf(up, WAITS) && !entry) report(node, 'imports lazily: use lazyModule, inRun or pageWait');
      } else if (TIMERS.has(name) && onPage) {
        report(node, `starts a bare timer: use ${TIMERS.get(name)}`);
      } else if (name === 'fetch' && onPage) {
        report(node, 'sends a bare request: use the API client, runFetch or pageFetch');
      } else if (name === 'request' && owner?.replace(/[?!]/g, '').endsWith('locks')) {
        report(node, 'takes a bare browser lock: use runLock or pageLock');
      } else if (name === 'open' && file !== DATABASE_OPENER && owner?.replace(/[?!]/g, '').endsWith('indexedDB')) {
        report(node, 'opens a browser database: use openDeviceDatabase');
      } else if ((BODY_READS.has(name) && owner !== null && node.arguments.length === 0)
        || (onPage && name === 'createImageBitmap') || owner?.replace(/[?!]/g, '').endsWith('subtle')) {
        if (!isCallOf(parentPast(node), WAITS)) report(node, `waits on ${name}(): wrap it in inRun or pageWait`);
      }
    } else if (ts.isNewExpression(node) && STREAMS.has(node.expression.getText(source))) {
      if (!isCallOf(parentPast(node), new Set(['closeWithRun', 'pageOwned']))) {
        report(node, `opens a ${node.expression.getText(source)}: wrap it in closeWithRun or pageOwned`);
      }
    }
    ts.forEachChild(node, anywhere);
  };
  anywhere(source);
  return found;
}

const readList = (path) => existsSync(join(root, path))
  ? readFileSync(join(root, path), 'utf8').split('\n').filter((line) => line && !line.startsWith('#'))
  : [];
const unsorted = new Map(LISTS.flatMap((list) => readList(list).map((file) => [file, list])));
const files = execFileSync('git', ['-C', root, 'ls-files', '-co', '--exclude-standard', SRC], { encoding: 'utf8', maxBuffer: 1 << 26 })
  .split('\n').filter((f) => /\.tsx?$/.test(f) && !NOT_SHIPPED.test(f) && !DEFINES_THE_NAMES.has(f) && existsSync(join(root, f)));

const listing = process.argv.includes('--files');
let failed = false;
const dirty = new Set();
for (const file of files) {
  const found = inspect(file);
  if (found.length === 0) continue;
  dirty.add(file);
  if (listing) {
    console.log(file);
    continue;
  }
  if (unsorted.has(file) && !process.argv.includes('--all')) continue;
  failed = true;
  for (const { line, why } of found) console.error(`${file}:${line}: ${why}`);
}
if (listing) process.exit(0);
for (const [file, list] of unsorted) {
  if (dirty.has(file)) continue;
  failed = true;
  console.error(`${list}: ${file} is sorted or gone. Remove its line.`);
}
if (failed) {
  console.error('\nEvery piece of client state belongs to the bound workspace or to the page.');
  console.error('See docs/plans/2027-01-01-global-view-one-client.md.');
  process.exit(1);
}
console.log(`✓ client state names its owner (${unsorted.size} files still to sort)`);
