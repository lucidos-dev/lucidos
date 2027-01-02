import { useLayoutEffect, useRef } from 'preact/hooks';
import { pageOwned, pageState } from '../../store/workspaceState';

export const emojiFont = '"Apple Color Emoji", "Segoe UI Emoji", "Noto Color Emoji", emoji, sans-serif';
const sampleEm = 32;
const shifts = pageOwned(new Map<string, number>());
const sampler = pageState<CanvasRenderingContext2D | null | undefined>(undefined);

function inkShift(emoji: string): number {
  const cached = shifts.get(emoji);
  if (cached !== undefined) return cached;
  if (sampler.current === undefined && typeof CanvasRenderingContext2D !== 'undefined') {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = sampleEm * 3;
    sampler.current = canvas.getContext('2d', { willReadFrequently: true });
    if (sampler.current) sampler.current.font = `${sampleEm}px ${emojiFont}`;
  }
  if (!sampler.current) return 0;

  const { width, height } = sampler.current.canvas;
  const { width: advance, fontBoundingBoxAscent: ascent, fontBoundingBoxDescent: descent } = sampler.current.measureText(emoji);
  if (!Number.isFinite(ascent - descent) || advance > width - sampleEm) return 0;
  const baseline = sampleEm * 2;
  sampler.current.clearRect(0, 0, width, height);
  sampler.current.fillText(emoji, sampleEm / 2, baseline);
  let pixels: Uint8ClampedArray;
  try {
    pixels = sampler.current.getImageData(0, 0, width, height).data;
  } catch {
    sampler.current = null;
    return 0;
  }

  let inkTop = height;
  let inkBottom = 0;
  for (let y = 0; y < height; y++) {
    for (let alpha = y * width * 4 + 3, end = alpha + width * 4; alpha < end; alpha += 4) {
      if (pixels[alpha] < 128) continue;
      inkTop = Math.min(inkTop, y);
      inkBottom = y + 1;
      break;
    }
  }
  const lineBoxCenter = baseline - (ascent - descent) / 2;
  const inkCenter = (inkTop + inkBottom) / 2;
  const shift = inkTop >= inkBottom || inkTop === 0 || inkBottom === height ? 0 : (lineBoxCenter - inkCenter) / sampleEm;
  if (shifts.size >= 4096) shifts.clear();
  shifts.set(emoji, shift);
  return shift;
}

export function ReactionEmoji({ emoji, className }: {
  emoji: string; className?: string;
}) {
  const ref = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const glyph = ref.current;
    if (!glyph) return;
    glyph.style.setProperty('--emoji-ink-shift', `${inkShift(emoji)}em`);
  }, [emoji]);
  return <span ref={ref} class={className ? `reaction-emoji ${className}` : 'reaction-emoji'} style={{ fontFamily: emojiFont }}>{emoji}</span>;
}
