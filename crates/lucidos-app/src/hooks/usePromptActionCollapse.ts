import { useState, useLayoutEffect, useRef } from 'preact/hooks';
import type { RefObject } from 'preact';
import { getRemPx } from '../utils/dom';
import { useFontMetricsResize } from '../components/chat/promptResize';
import type { ComposerCompact } from './useComposerCompact';
import { computeFitsInOneRow, contentWidthOf } from './useFitsInOneRow';

export const FOLD_KEY_ATTR = 'data-fold-key';

const GAPPED_CLUSTER = '.prompt-actions-right';

export type FoldGroup = 'row' | 'cluster';

export interface PromptCollapseInput {
  containerWidth: number;
  pinnedWidth: number;
  memberWidths: readonly number[];
  memberGroups: readonly FoldGroup[];
  pinnedClusterCount: number;
  gapPx: number;
  moreWidth: number;
}

export function computePromptCollapse(input: PromptCollapseInput): number {
  const {
    containerWidth, pinnedWidth, memberWidths, memberGroups,
    pinnedClusterCount, gapPx, moreWidth,
  } = input;
  const total = memberWidths.length;
  const canFoldOne = total > 0 && memberWidths[0] > moreWidth + 1;
  const candidates: number[] = [];
  for (let folded = 0; folded <= total; folded++) {
    if (folded === 1 && !canFoldOne) continue;
    candidates.push(folded);
  }

  let best = candidates[0];
  let bestWidth = Infinity;
  for (const folded of candidates) {
    let standing = 0;
    let inCluster = pinnedClusterCount;
    for (let i = folded; i < total; i++) {
      standing += memberWidths[i];
      if (memberGroups[i] === 'cluster') inCluster++;
    }
    const width = (folded > 0 ? moreWidth : 0) + standing + Math.max(0, inCluster - 1) * gapPx;
    if (computeFitsInOneRow([pinnedWidth, width], containerWidth, 0, 0)) return folded;
    if (width < bestWidth) { bestWidth = width; best = folded; }
  }
  return best;
}

export function leastWidthOf(item: HTMLElement): number {
  const width = item.getBoundingClientRect().width;
  const { flexShrink, minWidth } = getComputedStyle(item);
  const floor = parseFloat(minWidth);
  return Number(flexShrink) > 0 && floor > 0 ? Math.min(width, floor) : width;
}

export function usePromptActionCollapse(
  containerRef: RefObject<HTMLElement>,
  memberKeys: readonly string[],
  memberGroups: readonly FoldGroup[],
  compact: ComposerCompact = null,
  gapRem = 0.5,
): number {
  const [folded, setFolded] = useState(0);
  const widths = useRef<Map<string, number>>(new Map());
  const keys = memberKeys.join(' ');
  const [fontMetrics, setFontMetrics] = useState(0);
  useFontMetricsResize(() => setFontMetrics((n) => n + 1));
  useLayoutEffect(() => {
    widths.current = new Map();
    setFolded(0);
  }, [keys, compact, fontMetrics]);
  useLayoutEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    const measure = () => {
      const seen = widths.current;
      let pinnedWidth = 0;
      let moreWidth = 0;
      let pinnedClusterCount = 0;
      container.querySelectorAll<HTMLElement>('[data-row-item]').forEach((item) => {
        const width = leastWidthOf(item);
        const key = item.getAttribute(FOLD_KEY_ATTR);
        if (key === '') { moreWidth = width; return; }
        if (key !== null) { seen.set(key, width); return; }
        pinnedWidth += width;
        if (item.closest(GAPPED_CLUSTER)) pinnedClusterCount++;
      });
      const fallback = moreWidth || seen.values().next().value || 0;
      const next = computePromptCollapse({
        containerWidth: contentWidthOf(container),
        pinnedWidth,
        memberWidths: memberKeys.map((k) => seen.get(k) ?? fallback),
        memberGroups,
        pinnedClusterCount,
        gapPx: gapRem * getRemPx(),
        moreWidth: moreWidth || fallback,
      });
      setFolded((prev) => (prev === next ? prev : next));
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(container);
    const mo = new MutationObserver(measure);
    mo.observe(container, { childList: true, subtree: true, characterData: true });
    return () => {
      ro.disconnect();
      mo.disconnect();
    };
  }, [containerRef, keys, compact, fontMetrics, gapRem, memberKeys, memberGroups]);
  return folded;
}
