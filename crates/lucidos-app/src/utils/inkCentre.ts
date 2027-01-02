import { pageOwned } from '../store/workspaceState';
export const MEASURE_PX = 100;

const shifts = pageOwned(new Map<string, number>());

export type InkStyle = Pick<CSSStyleDeclaration, 'fontStyle' | 'fontWeight' | 'fontFamily'> & {
  fontSize?: string;
};

export function measureSizePx(fontSize?: string): number {
  const parsed = fontSize ? Number.parseFloat(fontSize) : Number.NaN;
  return Number.isFinite(parsed) && parsed > 0 ? Math.min(parsed, MEASURE_PX) : MEASURE_PX;
}

export function inkFont(style: InkStyle, px = measureSizePx(style.fontSize)): string {
  const italic = style.fontStyle === 'italic' ? 'italic ' : '';
  return `${italic}${style.fontWeight} ${px}px ${style.fontFamily}`;
}

export function drawnInkShift({ text, font, px, scale }: {
  text: string;
  font: string;
  px: number;
  scale?: number;
}): number | null {
  const sizing = new OffscreenCanvas(1, 1).getContext('2d');
  if (!sizing) return null;
  sizing.font = font;
  if (!sizing.font.includes(`${px}px`)) return null;
  const advance = sizing.measureText(text).width;
  const s = scale ?? (px < 40 ? 4 : 1);
  const pad = Math.ceil(px);
  const width = Math.ceil((advance + 2 * pad) * s);
  const height = Math.ceil(2 * px * s);
  const ctx = new OffscreenCanvas(width, height).getContext('2d', { willReadFrequently: true });
  if (!ctx) return null;
  if (s !== 1) ctx.scale(s, s);
  ctx.font = font;
  ctx.fillText(text, pad, px * 1.4);
  const rgba = ctx.getImageData(0, 0, width, height).data;
  let first = width;
  let last = -1;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      if (rgba[(y * width + x) * 4 + 3] > 127) {
        first = Math.min(first, x);
        last = Math.max(last, x);
      }
    }
  }
  if (last < 0) return null;
  const inkMiddle = (first + last + 1) / (2 * s) - pad;
  return (advance / 2 - inkMiddle) / px;
}

export function measureInkShift(text: string, style: InkStyle): number {
  if (!text.trim() || typeof OffscreenCanvas === 'undefined') return 0;
  const px = measureSizePx(style.fontSize);
  const font = inkFont(style, px);
  const key = `${font}\n${text}`;
  const cached = shifts.get(key);
  if (cached !== undefined) return cached;
  const shift = drawnInkShift({ text, font, px }) ?? 0;
  if (document.fonts?.check(font, text) ?? true) shifts.set(key, shift);
  return shift;
}
