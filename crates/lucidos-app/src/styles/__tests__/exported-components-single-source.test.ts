import { describe, it, expect, vi } from 'vitest';
import postcss, { type Root } from 'postcss';
import { cssRules, ENGINE_SERVED_CSS, REPO_ROOT, selectorList, styleSheetPaths } from './css-rule-helpers';

const { readFileSync } = await vi.importActual<{ readFileSync(path: string, encoding: 'utf8'): string }>('node:fs');
const app = 'crates/lucidos-app/src';
const frame = ENGINE_SERVED_CSS[0];
const exported = [
  `${app}/styles/global/shared-components.css`,
  `${app}/styles/global/surface.css`,
  `${app}/styles/global/text-input.css`,
];
const read = (path: string): string => readFileSync(`${REPO_ROOT}/${path}`, 'utf8');
const parse = (path: string): Root => postcss.parse(read(path), { from: path });
const shared = exported.map(parse);

function baseClasses(selector: string): string[] {
  return selectorList(selector).flatMap(one => {
    const match = /^(?:\.(?<bare>[\w-]+)|:where\(\.(?<wrapped>[\w-]+)\))$/.exec(one);
    return match ? [match.groups!.bare ?? match.groups!.wrapped] : [];
  });
}

function keyframes(root: Root, name: string): number {
  let count = 0;
  root.walkAtRules('keyframes', at => { if (at.params === name) count++; });
  return count;
}

function declaredTokens(roots: Root[]): Set<string> {
  const names = new Set<string>();
  for (const root of roots) {
    root.walkDecls(decl => { if (decl.prop.startsWith('--')) names.add(decl.prop); });
    root.walkAtRules('property', at => { names.add(at.params); });
  }
  return names;
}

const otherSheets = () => [...new Set([
  ...styleSheetPaths(`${REPO_ROOT}/${app}`).map(path => path.slice(REPO_ROOT.length + 1)),
  ...ENGINE_SERVED_CSS,
])].filter(path => !exported.includes(path));

describe('the components apps get are authored in the shared sheets', () => {
  it('never gives a shared class a second base rule in a host or frame-only sheet', () => {
    const owners = new Map(exported.slice(0, 2).flatMap(path => cssRules(read(path))
      .filter(rule => !rule.atRules)
      .flatMap(rule => baseClasses(rule.selector).map(name => [name, path] as const))));
    owners.set('text-input', exported[2]);
    expect(owners.has('surface')).toBe(true);
    expect(owners.has('disclosure-body')).toBe(true);
    const copies: string[] = [];
    for (const path of [...exported, ...otherSheets()]) {
      for (const rule of cssRules(read(path))) {
        if (rule.atRules || !baseClasses(rule.selector).some(name => owners.has(name) && owners.get(name) !== path)) continue;
        if (path === frame && rule.selector === '.list-row-info' && rule.props.size === 1
          && rule.props.get('font-size') === 'var(--font-size-md)') continue;
        if (path === ENGINE_SERVED_CSS[2] && [...rule.props.values()].every(value =>
          value.startsWith('var(--part-app-control-'))) continue;
        copies.push(`${path}: ${rule.selector}`);
      }
    }
    expect(copies).toEqual([]);
  });

  it('declares the spinner keyframes once, beside the spinner', () => {
    expect(keyframes(shared[0], 'spin')).toBe(1);
    for (const path of [...exported.slice(1), ...otherSheets()]) {
      expect(keyframes(parse(path), 'spin'), `${path} declares @keyframes spin again`).toBe(0);
    }
  });

  it('reads only tokens that resolve in the host AND in an app frame', () => {
    const host = declaredTokens([parse(`${app}/styles/global/base.css`)]);
    const iframe = declaredTokens([parse(frame)]);
    const ownTokens = declaredTokens(shared);
    const unresolved = new Set<string>();
    for (const root of shared) root.walkDecls(decl => {
      for (const [, name, comma] of decl.value.matchAll(/var\(\s*(--[\w-]+)\s*(,)?/g)) {
        if (comma || ownTokens.has(name)) continue;
        if (!host.has(name)) unresolved.add(`${name} (base.css) in ${decl.parent?.toString().split('{')[0].trim()}`);
        if (!iframe.has(name)) unresolved.add(`${name} (sdk_iframe.css) in ${decl.parent?.toString().split('{')[0].trim()}`);
      }
    });
    expect([...unresolved], 'Define the token on both surfaces or provide an explicit fallback.').toEqual([]);
  });
});
