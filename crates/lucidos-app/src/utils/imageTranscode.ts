import type { ImageVerdict } from './imageBytes';
import { safeRevokeObjectUrl } from './objectUrl';
import { inRun, onRunEnd, pageWait, runSignal } from '../store/workspaceRun';

export const SVG_MIME = 'image/svg+xml';
const PNG_MIME = 'image/png';
const JPEG_MIME = 'image/jpeg';
export const MAX_CANVAS_SIDE = 4096;
export const MAX_CANVAS_PIXELS = MAX_CANVAS_SIDE * MAX_CANVAS_SIDE;
export const MAX_TRANSCODED_BYTES = 95 * 1024 * 1024;
const DEFAULT_SVG_SIDE = 1024;
const CANVAS_MIME: ReadonlyMap<string, string> = new Map([
  ['image/heic', JPEG_MIME],
  ['image/tiff', PNG_MIME],
  ['image/bmp', PNG_MIME],
  ['image/x-icon', PNG_MIME],
  ['image/avif', PNG_MIME],
  [SVG_MIME, PNG_MIME],
]);

export interface PreparedImage {
  file: File;
  localPreviewUsable: boolean;
}

export function needsImageTranscode(mime: string): boolean {
  return CANVAS_MIME.has(mime);
}

export function isSvgUpload(verdict: ImageVerdict, name: string, mime: string): boolean {
  if (verdict.kind !== 'unsupported') return false;
  if (verdict.id === 'SVG') return true;
  return verdict.id === null && (mime === SVG_MIME || name.toLowerCase().endsWith('.svg'));
}

export function fitCanvasDimensions(width: number, height: number): { width: number; height: number } {
  if (width <= 0 || height <= 0) return { width: 0, height: 0 };
  const scale = Math.min(
    1,
    MAX_CANVAS_SIDE / Math.max(width, height),
    Math.sqrt(MAX_CANVAS_PIXELS / (width * height)),
  );
  return {
    width: Math.max(1, Math.round(width * scale)),
    height: Math.max(1, Math.round(height * scale)),
  };
}

export async function prepareImageForUpload(file: File): Promise<PreparedImage> {
  const targetMime = CANVAS_MIME.get(file.type);
  if (!targetMime) return { file, localPreviewUsable: true };
  try {
    const { blob, mime } = file.type === SVG_MIME
      ? { blob: await rasterizeSvg(file), mime: PNG_MIME }
      : await transcodeBitmap(file, targetMime);
    const ext = mime === PNG_MIME ? 'png' : 'jpg';
    const name = `${file.name.replace(/\.[^.]+$/, '')}.${ext}`;
    return { file: new File([blob], name, { type: mime }), localPreviewUsable: true };
  } catch {
    if (file.type === SVG_MIME) throw new Error(`Can't attach "${file.name}": the SVG could not be rendered. Save it as PNG first.`);
    return { file, localPreviewUsable: false };
  }
}

async function transcodeBitmap(file: File, mime: string): Promise<{ blob: Blob; mime: string }> {
  const signal = runSignal();
  const decode = pageWait(createImageBitmap(file, { imageOrientation: 'from-image' }));
  const bitmap = await inRun(decode.then((decoded) => {
    if (signal.aborted) decoded.close();
    return decoded;
  }));
  const stopOnEnd = onRunEnd(() => bitmap.close());
  try {
    let encoded = await encodeCanvas(bitmap, bitmap.width, bitmap.height, mime);
    let outputMime = mime;
    if (encoded.size > MAX_TRANSCODED_BYTES && mime === PNG_MIME) {
      encoded = await encodeCanvas(bitmap, bitmap.width, bitmap.height, JPEG_MIME);
      outputMime = JPEG_MIME;
    }
    if (encoded.size > MAX_TRANSCODED_BYTES && file.size <= MAX_TRANSCODED_BYTES) {
      throw new Error('Encoded image exceeds upload limit');
    }
    return { blob: encoded, mime: outputMime };
  } finally {
    stopOnEnd();
    bitmap.close();
  }
}

async function rasterizeSvg(file: File): Promise<Blob> {
  const url = URL.createObjectURL(file);
  const stopOnEnd = onRunEnd(() => safeRevokeObjectUrl(url));
  try {
    const img = new Image();
    img.src = url;
    await inRun(img.decode());
    const width = img.naturalWidth > 0 ? img.naturalWidth : DEFAULT_SVG_SIDE;
    const height = img.naturalHeight > 0 ? img.naturalHeight : DEFAULT_SVG_SIDE;
    return await encodeCanvas(img, width, height, PNG_MIME);
  } finally {
    stopOnEnd();
    safeRevokeObjectUrl(url);
  }
}

async function encodeCanvas(image: CanvasImageSource, width: number, height: number, mime: string): Promise<Blob> {
  const fitted = fitCanvasDimensions(width, height);
  if (fitted.width <= 0 || fitted.height <= 0) throw new Error('Image has empty dimensions');
  const canvas = document.createElement('canvas');
  canvas.width = fitted.width;
  canvas.height = fitted.height;
  try {
    const context = canvas.getContext('2d');
    if (!context) throw new Error('No canvas context');
    context.drawImage(image, 0, 0, fitted.width, fitted.height);
    const blob = await inRun(new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, mime))
      .finally(() => { canvas.width = canvas.height = 0; }));
    if (!blob || blob.type !== mime) throw new Error(`Canvas could not encode ${mime}`);
    return blob;
  } finally {
    canvas.width = canvas.height = 0;
  }
}
