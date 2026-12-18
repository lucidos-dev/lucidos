
export const ALLOWED_IMAGE_MIMES = [
  'image/png',
  'image/jpeg',
  'image/webp',
  'image/gif',
  'image/heic',
  'image/tiff',
  'image/bmp',
  'image/x-icon',
  'image/avif',
] as const;

export type AllowedImageMime = (typeof ALLOWED_IMAGE_MIMES)[number];

export const HEIC_BRANDS = ['heic', 'heix', 'hevc', 'hevx', 'mif1', 'msf1'] as const;
export const AVIF_BRANDS = ['avif', 'avis'] as const;

export const UNSUPPORTED_IMAGE_FORMATS = [
  { id: 'SVG', label: 'an SVG vector image' },
  { id: 'PDF', label: 'a PDF document' },
] as const;

export type UnsupportedImageId = (typeof UNSUPPORTED_IMAGE_FORMATS)[number]['id'];

export type RejectedImage =
  | { kind: 'empty' }
  | { kind: 'unsupported'; id: UnsupportedImageId | null; label: string | null };

export type ImageVerdict = { kind: 'accepted'; mime: AllowedImageMime } | RejectedImage;

function matches(bytes: Uint8Array, signature: readonly number[], offset = 0): boolean {
  if (bytes.length < offset + signature.length) return false;
  for (let i = 0; i < signature.length; i++) {
    if (bytes[offset + i] !== signature[i]) return false;
  }
  return true;
}

function asciiCodes(text: string): number[] {
  return Array.from(text, (ch) => ch.charCodeAt(0));
}

function asciiAt(bytes: Uint8Array, offset: number, length: number): string {
  if (bytes.length < offset + length) return '';
  let out = '';
  for (let i = 0; i < length; i++) out += String.fromCharCode(bytes[offset + i]);
  return out;
}

export function sniffImageMime(bytes: Uint8Array): AllowedImageMime | null {
  if (matches(bytes, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) return 'image/png';
  if (matches(bytes, [0xff, 0xd8, 0xff])) return 'image/jpeg';
  if (bytes.length >= 12 && matches(bytes, asciiCodes('RIFF')) && matches(bytes, asciiCodes('WEBP'), 8)) {
    return 'image/webp';
  }
  if (matches(bytes, asciiCodes('GIF87a')) || matches(bytes, asciiCodes('GIF89a'))) return 'image/gif';
  if (matches(bytes, [0x49, 0x49, 0x2a, 0x00]) || matches(bytes, [0x4d, 0x4d, 0x00, 0x2a])) return 'image/tiff';
  if (matches(bytes, asciiCodes('BM'))) return 'image/bmp';
  if (matches(bytes, [0x00, 0x00, 0x01, 0x00])) return 'image/x-icon';
  return sniffFtyp(bytes);
}

function sniffFtyp(bytes: Uint8Array): AllowedImageMime | null {
  if (bytes.length < 12 || asciiAt(bytes, 4, 4) !== 'ftyp') return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const size = view.getUint32(0);
  const major = size === 1 ? 16 : 8;
  if (bytes.length < major + 4) return null;
  const boxSize = size === 1 ? Number(view.getBigUint64(8)) : size || bytes.length;
  const end = Math.min(bytes.length, boxSize);
  if (end < major + 4) return null;

  let heic = false;
  for (let offset = major; offset + 4 <= end; offset += offset === major ? 8 : 4) {
    const brand = asciiAt(bytes, offset, 4);
    if ((AVIF_BRANDS as readonly string[]).includes(brand)) return 'image/avif';
    heic ||= (HEIC_BRANDS as readonly string[]).includes(brand);
  }
  return heic ? 'image/heic' : null;
}

const SVG_SNIFF_LIMIT = 512;

function looksLikeSvg(bytes: Uint8Array): boolean {
  const head = asciiAt(bytes, 0, Math.min(bytes.length, SVG_SNIFF_LIMIT)).toLowerCase();
  const start = head.trimStart();
  if (start.startsWith('<svg')) return true;
  return start.startsWith('<?xml') && head.includes('<svg');
}

export function describeUnsupportedImage(bytes: Uint8Array): UnsupportedImageId | null {
  if (matches(bytes, asciiCodes('%PDF-'))) return 'PDF';
  if (looksLikeSvg(bytes)) return 'SVG';
  return null;
}

function labelFor(id: UnsupportedImageId): string {
  const found = UNSUPPORTED_IMAGE_FORMATS.find((f) => f.id === id);
  return found ? found.label : id;
}

export function sniffImageBytes(bytes: Uint8Array): ImageVerdict {
  if (bytes.length === 0) return { kind: 'empty' };
  const mime = sniffImageMime(bytes);
  if (mime) return { kind: 'accepted', mime };
  const id = describeUnsupportedImage(bytes);
  return { kind: 'unsupported', id, label: id ? labelFor(id) : null };
}

export function imageRejectionMessage(
  verdict: RejectedImage,
  name: string,
  declaredMime: string,
): string {
  const named = name ? `"${name}"` : 'that image';
  if (verdict.kind === 'empty') {
    return `Nothing to attach: ${named} is empty (0 bytes). Copy or pick the image again.`;
  }
  if (verdict.label) {
    return `Can't attach ${named}: that's ${verdict.label}. Save it as PNG or JPEG first.`;
  }
  const labelled = declaredMime ? ` (labelled ${declaredMime})` : '';
  return `Can't attach ${named}: those bytes aren't an image Lucidos can read${labelled}.`;
}
