export function resolvedTokenHex(name: `--${string}`): string | null {
  if (typeof document === 'undefined' || !document.body) return null;
  if (getComputedStyle(document.documentElement).getPropertyValue(name).trim() === '') return null;
  const probe = document.createElement('span');
  probe.style.display = 'none';
  probe.style.color = `var(${name})`;
  document.body.appendChild(probe);
  const computed = getComputedStyle(probe).color;
  probe.remove();
  if (!computed) return null;

  const canvas = document.createElement('canvas');
  canvas.width = 1;
  canvas.height = 1;
  const ctx = canvas.getContext('2d', { willReadFrequently: true });
  if (!ctx) return null;
  ctx.fillStyle = computed;
  ctx.fillRect(0, 0, 1, 1);
  const [r, g, b, a] = ctx.getImageData(0, 0, 1, 1).data;
  if (a === 0) return null;
  return `#${[r, g, b].map(c => c.toString(16).padStart(2, '0')).join('')}`;
}

const DARK_HEADER_LUMINANCE_CEILING = 0.35;

export function isDarkHex(hex: string): boolean {
  const m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(hex.trim());
  if (!m) return false;
  const digits = m[1].length === 3
    ? m[1].split('').map(c => c + c).join('')
    : m[1];
  const channel = (offset: number): number => {
    const s = parseInt(digits.slice(offset, offset + 2), 16) / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  const luminance = 0.2126 * channel(0) + 0.7152 * channel(2) + 0.0722 * channel(4);
  return luminance < DARK_HEADER_LUMINANCE_CEILING;
}
