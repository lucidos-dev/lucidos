import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { relative, resolve } from 'node:path';
import {
  cssRules, ENGINE_SERVED_CSS, REPO_ROOT, selectorList, styleSheetPaths, type CssRule,
} from './css-rule-helpers';

const paths: string[] = [...new Set([
  ...styleSheetPaths(resolve(REPO_ROOT, 'crates/lucidos-app/src')),
  ...ENGINE_SERVED_CSS.map((path) => resolve(REPO_ROOT, path)),
])];

const sheets: { file: string; rules: CssRule[] }[] = paths.map((path) => ({
  file: relative(REPO_ROOT, path),
  rules: cssRules(readFileSync(path, 'utf-8')),
}));

const all = sheets.flatMap(({ file, rules }) => rules.map((rule) => ({ file, rule })));
const where = ({ file, rule }: { file: string; rule: CssRule }) => `${file}: ${rule.selector}`;

function isSpecificityPin(member: string, members: string[]): boolean {
  return members.includes(member.replace(/:hover/g, ''));
}

const TOUCH_CLASS_GATE = 'body:not(.is-touch)';
const TOUCH_CLASS_SHOW = 'body.is-touch';

const PAINT_PROPS = ['background', 'background-color', 'background-image', 'box-shadow'];

function isHoverOnlyGate(atRules: string, member: string): boolean {
  return atRules.includes('(hover: hover)') || member.startsWith(TOUCH_CLASS_GATE);
}

function isTouchGate(atRules: string, member: string): boolean {
  return atRules.includes('(hover: none)')
    || atRules.includes('(pointer: coarse)')
    || atRules.includes('(any-pointer: coarse)')
    || member.startsWith(TOUCH_CLASS_SHOW);
}

function hidesTarget(props: Map<string, string>): boolean {
  return props.get('opacity') === '0' || props.get('visibility') === 'hidden';
}

function revealsOnHover(props: Map<string, string>): boolean {
  const opacity = props.get('opacity');
  if (opacity !== undefined && parseFloat(opacity) > 0) return true;
  return props.get('visibility') === 'visible';
}

function handlesOnTouch(props: Map<string, string>): boolean {
  const opacity = props.get('opacity');
  if (opacity !== undefined && parseFloat(opacity) > 0) return true;
  return props.get('visibility') === 'visible' || props.get('display') === 'none';
}

function stripHover(selector: string): string {
  return selector.replace(/:hover/g, '').replace(/\s+/g, ' ').trim();
}

function subjectOf(selector: string): string {
  const parts = selector.trim().split(/[\s>+~]+/);
  return parts[parts.length - 1] ?? '';
}

function targetsSameElement(candidate: string, hoverMember: string): boolean {
  const stripped = stripHover(hoverMember);
  const subject = subjectOf(stripped);
  const norm = candidate.replace(/\s+/g, ' ').trim();
  return norm === stripped || (!!subject && norm === subject) || (!!subject && subjectOf(norm) === subject);
}

function isStateQualifiedHider(member: string): boolean {
  return /:focus(?:-visible|-within)?\b|:disabled\b|\[data-/.test(member);
}

function maxSpecificity(a: [number, number, number], b: [number, number, number]): [number, number, number] {
  if (a[0] !== b[0]) return a[0] > b[0] ? a : b;
  if (a[1] !== b[1]) return a[1] > b[1] ? a : b;
  return a[2] >= b[2] ? a : b;
}

function selectorSpecificity(selector: string): [number, number, number] {
  const withoutWhere = selector.replace(/:where\([^)]*\)/g, '');
  let extra: [number, number, number] = [0, 0, 0];
  const noFunctional = withoutWhere.replace(/:(?:is|not|has)\(([^)]*)\)/g, (_, inner: string) => {
    const best = inner.split(',').reduce<[number, number, number]>(
      (acc, alt) => maxSpecificity(acc, selectorSpecificity(alt)),
      [0, 0, 0],
    );
    extra = [extra[0] + best[0], extra[1] + best[1], extra[2] + best[2]];
    return ' ';
  });
  const attrs = noFunctional.match(/\[[^\]]+\]/g)?.length ?? 0;
  const noAttrs = noFunctional.replace(/\[[^\]]+\]/g, '');
  const pseudoElements = noAttrs.match(/::[a-zA-Z0-9_-]+/g)?.length ?? 0;
  const noPseudoElements = noAttrs.replace(/::[a-zA-Z0-9_-]+/g, '');
  const ids = noPseudoElements.match(/#[a-zA-Z0-9_-]+/g)?.length ?? 0;
  const classes = noPseudoElements.match(/\.[a-zA-Z0-9_-]+/g)?.length ?? 0;
  const pseudoClasses = noPseudoElements.match(/:[a-zA-Z0-9_-]+(?:\([^)]*\))?/g)?.length ?? 0;
  const typesOnly = noPseudoElements
    .replace(/#[a-zA-Z0-9_-]+/g, ' ')
    .replace(/\.[a-zA-Z0-9_-]+/g, ' ')
    .replace(/:[a-zA-Z0-9_-]+(?:\([^)]*\))?/g, ' ')
    .replace(/[>+~*]/g, ' ');
  const types = (typesOnly.match(/\b[a-zA-Z][a-zA-Z0-9_-]*\b/g)?.length ?? 0) + pseudoElements;
  return [extra[0] + ids, extra[1] + classes + attrs + pseudoClasses, extra[2] + types];
}

function beatsInCascade(
  overrideSelector: string,
  overrideIndex: number,
  hideSelector: string,
  hideIndex: number,
): boolean {
  const [oId, oCls, oType] = selectorSpecificity(overrideSelector);
  const [hId, hCls, hType] = selectorSpecificity(hideSelector);
  if (oId !== hId) return oId > hId;
  if (oCls !== hCls) return oCls > hCls;
  if (oType !== hType) return oType > hType;
  return overrideIndex >= hideIndex;
}

function findStrandedHoverHidden(sheetList: { file: string; rules: CssRule[] }[]): string[] {
  const stranded: string[] = [];
  for (const { file, rules } of sheetList) {
    const hoverReveals = rules.flatMap((rule) => {
      if (!revealsOnHover(rule.props)) return [];
      return selectorList(rule.selector).filter((m) => m.includes(':hover'));
    });
    if (hoverReveals.length === 0) continue;

    for (let hideIndex = 0; hideIndex < rules.length; hideIndex++) {
      const rule = rules[hideIndex];
      if (rule.atRules.includes('@keyframes') || !hidesTarget(rule.props)) continue;
      const pointerDisabled = rule.props.get('pointer-events') === 'none';
      for (const member of selectorList(rule.selector)) {
        if (isHoverOnlyGate(rule.atRules, member) || isStateQualifiedHider(member)) continue;
        const matchedHover = hoverReveals.find((h) =>
          targetsSameElement(member, h) && !(pointerDisabled && subjectOf(h).includes(':hover')));
        if (!matchedHover) continue;

        const hasTouchSolution = rules.some((other, otherIndex) =>
          handlesOnTouch(other.props)
            && selectorList(other.selector).some((m) =>
              isTouchGate(other.atRules, m)
              && targetsSameElement(m, matchedHover)
              && beatsInCascade(m, otherIndex, member, hideIndex)));
        if (!hasTouchSolution) {
          stranded.push(`${file}: ${member} (revealed only by ${matchedHover})`);
        }
      }
    }
  }
  return stranded;
}

describe('a tap paints no background', () => {
  it('turns the tap highlight off once, on each root', () => {
    const setters = all.filter(({ rule }) => rule.props.has('-webkit-tap-highlight-color'));
    expect(setters.map(where)).toEqual([
      'crates/lucidos-app/src/styles/global/base.css: html',
      'crates/lucidos-api/src/api/sdk_iframe.css: html',
    ]);
    for (const { rule } of setters) {
      expect(rule.props.get('-webkit-tap-highlight-color')).toBe('transparent');
    }
  });

  it('keeps every hover on a pointer', () => {
    const ungated = all.filter(({ rule }) => {
      if (rule.atRules.includes('(hover: hover)')) return false;
      const members = selectorList(rule.selector);
      return members.some((m) =>
        m.includes(':hover') && !isSpecificityPin(m, members) && !m.startsWith(TOUCH_CLASS_GATE));
    });
    expect(ungated.map(where)).toEqual([]);
  });

  it('paints no fill on press', () => {
    const fills = all.filter(({ rule }) =>
      rule.selector.includes(':active') && PAINT_PROPS.some((p) => rule.props.has(p)));
    expect(fills.map(where)).toEqual([]);
  });

  it('never leaves a hover-revealed control hidden on touch devices', () => {
    expect(findStrandedHoverHidden(sheets)).toEqual([]);

    const broken = cssRules(`
      .item-actions { opacity: 0; }
      @media (hover: hover) {
        .item:hover .item-actions { opacity: 1; }
      }
    `);
    expect(findStrandedHoverHidden([{ file: 'synthetic.css', rules: broken }])).toEqual([
      'synthetic.css: .item-actions (revealed only by .item:hover .item-actions)',
    ]);

    const prefixCollision = cssRules(`
      .item-actions { opacity: 0; }
      .item:hover .item-actions { opacity: 1; }
      .item-actions-count { opacity: 0.6; }
    `);
    expect(findStrandedHoverHidden([{ file: 'prefix.css', rules: prefixCollision }])).toEqual([
      'prefix.css: .item-actions (revealed only by .item:hover .item-actions)',
    ]);

    const activationOnly = cssRules(`
      .row-action { opacity: 0; }
      @media (hover: hover) {
        .row:hover .row-action { opacity: 1; }
      }
      .row-action[aria-expanded="true"],
      .row-action.is-expanded { opacity: 1; }
    `);
    expect(findStrandedHoverHidden([{ file: 'expanded.css', rules: activationOnly }])).toEqual([
      'expanded.css: .row-action (revealed only by .row:hover .row-action)',
    ]);

    const lowerSpecificity = cssRules(`
      .header .header-actions .icon-btn { opacity: 0; }
      @media (hover: hover) {
        .header:hover .header-actions .icon-btn { opacity: 1; }
      }
      @media (hover: none) {
        .icon-btn,
        :is(.header, .alternate-header) .icon-btn { opacity: 1; }
      }
    `);
    expect(findStrandedHoverHidden([{ file: 'cascade.css', rules: lowerSpecificity }])).toEqual([
      'cascade.css: .header .header-actions .icon-btn (revealed only by .header:hover .header-actions .icon-btn)',
    ]);
  });
});
