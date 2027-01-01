import { useLayoutEffect, useState } from 'preact/hooks';
import type { RefObject } from 'preact';
import { viewportIsMobile } from '../utils/viewport';
import { getRemPx } from '../utils/dom';
import { contentWidthOf } from './useFitsInOneRow';
import { useFontMetricsResize } from '../components/chat/promptResize';

export type ComposerCompact = null | 'picker' | 'all';

export const PICKER_COMPACT_MAX_REM = 36;
export const ACTION_COMPACT_MAX_REM = 21.5;

export function composerCompactFor(input: { phone: boolean; rowWidthPx: number; remPx: number }): ComposerCompact {
  if (input.rowWidthPx < ACTION_COMPACT_MAX_REM * input.remPx) return 'all';
  return input.phone || input.rowWidthPx < PICKER_COMPACT_MAX_REM * input.remPx ? 'picker' : null;
}

export function useComposerCompact(rowRef: RefObject<HTMLElement>): ComposerCompact {
  const phone = viewportIsMobile.value;
  const [compact, setCompact] = useState<ComposerCompact>(phone ? 'all' : null);
  const [fontMetrics, setFontMetrics] = useState(0);
  useFontMetricsResize(() => setFontMetrics((n) => n + 1));
  useLayoutEffect(() => {
    const row = rowRef.current;
    if (!row) return;
    const measure = () => setCompact(
      composerCompactFor({ phone, rowWidthPx: contentWidthOf(row), remPx: getRemPx() }),
    );
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(row);
    return () => ro.disconnect();
  }, [rowRef, fontMetrics, phone]);
  return compact;
}
