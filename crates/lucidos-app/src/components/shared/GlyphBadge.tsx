import type { JSX } from 'preact';
import { useLayoutEffect, useRef } from 'preact/hooks';
import { measureInkShift } from '../../utils/inkCentre';

function centreInk(badge: HTMLElement | null): void {
  if (!badge) return;
  const shift = measureInkShift(badge.textContent ?? '', getComputedStyle(badge));
  if (shift) badge.style.setProperty('--badge-ink-shift', `${shift.toFixed(4)}em`);
  else badge.style.removeProperty('--badge-ink-shift');
}

function computedTypographyKey(badge: HTMLElement): string {
  const s = getComputedStyle(badge);
  return `${s.fontStyle}\n${s.fontWeight}\n${s.fontSize}\n${s.fontFamily}`;
}

export function GlyphBadge({ children, ...props }: JSX.HTMLAttributes<HTMLSpanElement>) {
  const ref = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => centreInk(ref.current));
  useLayoutEffect(() => {
    const centre = () => centreInk(ref.current);
    document.fonts?.addEventListener('loadingdone', centre);
    const root = document.documentElement;
    let key = ref.current ? computedTypographyKey(ref.current) : '';
    const restyles = new MutationObserver(() => {
      if (!ref.current) return;
      const next = computedTypographyKey(ref.current);
      if (next === key) return;
      key = next;
      centre();
    });
    restyles.observe(root, { attributes: true, attributeFilter: ['style', 'data-theme-mode'] });
    return () => {
      document.fonts?.removeEventListener('loadingdone', centre);
      restyles.disconnect();
    };
  }, []);
  const text = typeof children === 'string' || typeof children === 'number';
  const single = text && String(children).trim().length === 1;
  return (
    <span {...props} data-badge-single={single ? '' : undefined} ref={ref}>
      {text ? <span class="badge-ink">{children}</span> : children}
    </span>
  );
}
