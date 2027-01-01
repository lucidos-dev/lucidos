// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  MAX_CANVAS_PIXELS,
  MAX_CANVAS_SIDE,
  MAX_TRANSCODED_BYTES,
  fitCanvasDimensions,
  prepareImageForUpload,
} from './imageTranscode';

const drawImage = vi.fn();
let output: Blob | null;
let imageDecode: ReturnType<typeof vi.fn>;

beforeEach(() => {
  output = new Blob(['encoded'], { type: 'image/png' });
  drawImage.mockClear();
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage } as unknown as CanvasRenderingContext2D);
  vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation((callback) => callback(output));
  vi.stubGlobal('URL', {
    createObjectURL: vi.fn(() => 'blob:svg-source'),
    revokeObjectURL: vi.fn(),
  });
  imageDecode = vi.fn(async () => {});
  vi.stubGlobal('Image', class {
    naturalWidth = 10;
    naturalHeight = 20;
    decode = imageDecode;
  });
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('prepareImageForUpload', () => {
  it.each([
    ['heic', 'image/heic', 'jpg', 'image/jpeg'],
    ['tiff', 'image/tiff', 'png', 'image/png'],
    ['bmp', 'image/bmp', 'png', 'image/png'],
    ['ico', 'image/x-icon', 'png', 'image/png'],
    ['avif', 'image/avif', 'png', 'image/png'],
  ])('uses browser-oriented pixels to transcode %s', async (ext, mime, targetExt, targetMime) => {
    const bitmap = { width: 20, height: 10, close: vi.fn() };
    const decode = vi.fn(async () => bitmap);
    vi.stubGlobal('createImageBitmap', decode);
    output = new Blob(['encoded'], { type: targetMime });
    const original = new File(['raw'], `photo.${ext}`, { type: mime });

    const result = await prepareImageForUpload(original);

    expect(decode).toHaveBeenCalledExactlyOnceWith(original, { imageOrientation: 'from-image' });
    expect(drawImage).toHaveBeenCalledExactlyOnceWith(bitmap, 0, 0, 20, 10);
    expect(HTMLCanvasElement.prototype.toBlob).toHaveBeenCalledWith(expect.any(Function), targetMime);
    expect(bitmap.close).toHaveBeenCalledOnce();
    expect(result).toMatchObject({ file: { name: `photo.${targetExt}`, type: targetMime }, localPreviewUsable: true });
  });

  it('keeps raw bytes but marks the local preview unusable when the bitmap decoder refuses', async () => {
    vi.stubGlobal('createImageBitmap', vi.fn().mockRejectedValue(new Error('decoder unavailable')));
    const original = new File(['raw'], 'photo.avif', { type: 'image/avif' });
    expect(await prepareImageForUpload(original)).toEqual({ file: original, localPreviewUsable: false });
  });

  it('closes the bitmap and falls back if canvas encoding fails', async () => {
    const bitmap = { width: 20, height: 10, close: vi.fn() };
    vi.stubGlobal('createImageBitmap', vi.fn(async () => bitmap));
    output = null;
    const original = new File(['raw'], 'photo.bmp', { type: 'image/bmp' });
    expect(await prepareImageForUpload(original)).toEqual({ file: original, localPreviewUsable: false });
    expect(bitmap.close).toHaveBeenCalledOnce();
  });

  it('rasterizes SVG in image context and releases the temporary URL', async () => {
    const svg = new File(['<svg xmlns="http://www.w3.org/2000/svg"/>'], 'shape.svg', { type: 'image/svg+xml' });
    const result = await prepareImageForUpload(svg);
    expect(imageDecode).toHaveBeenCalledOnce();
    expect(drawImage).toHaveBeenCalledWith(expect.objectContaining({ src: 'blob:svg-source' }), 0, 0, 10, 20);
    expect(result).toMatchObject({ file: { name: 'shape.png', type: 'image/png' }, localPreviewUsable: true });
    expect(URL.revokeObjectURL).toHaveBeenCalledExactlyOnceWith('blob:svg-source');
  });

  it('downscales high-megapixel bitmaps to stay within browser canvas limits', async () => {
    const bitmap = { width: 8064, height: 6048, close: vi.fn() };
    vi.stubGlobal('createImageBitmap', vi.fn(async () => bitmap));
    output = new Blob(['encoded'], { type: 'image/jpeg' });
    const original = new File(['raw'], 'iphone.heic', { type: 'image/heic' });

    const result = await prepareImageForUpload(original);
    const fitted = fitCanvasDimensions(8064, 6048);

    expect(fitted.width).toBeLessThanOrEqual(MAX_CANVAS_SIDE);
    expect(fitted.height).toBeLessThanOrEqual(MAX_CANVAS_SIDE);
    expect(fitted.width * fitted.height).toBeLessThanOrEqual(MAX_CANVAS_PIXELS);
    expect(drawImage).toHaveBeenCalledExactlyOnceWith(bitmap, 0, 0, fitted.width, fitted.height);
    expect(result).toMatchObject({ file: { name: 'iphone.jpg', type: 'image/jpeg' }, localPreviewUsable: true });
  });

  it('re-encodes oversized PNG transcodes as JPEG and falls back to raw if still over budget', async () => {
    const bitmap = { width: 4000, height: 3000, close: vi.fn() };
    vi.stubGlobal('createImageBitmap', vi.fn(async () => bitmap));
    const oversizedPng = { size: MAX_TRANSCODED_BYTES + 1, type: 'image/png' } as Blob;
    const smallJpeg = new Blob(['jpeg'], { type: 'image/jpeg' });
    const toBlob = vi.spyOn(HTMLCanvasElement.prototype, 'toBlob')
      .mockImplementationOnce((cb) => cb(oversizedPng))
      .mockImplementationOnce((cb) => cb(smallJpeg));
    const original = new File(['raw'], 'large.avif', { type: 'image/avif' });

    const jpegResult = await prepareImageForUpload(original);
    expect(toBlob).toHaveBeenNthCalledWith(1, expect.any(Function), 'image/png');
    expect(toBlob).toHaveBeenNthCalledWith(2, expect.any(Function), 'image/jpeg');
    expect(jpegResult).toMatchObject({ file: { name: 'large.jpg', type: 'image/jpeg' }, localPreviewUsable: true });

    const oversizedJpeg = { size: MAX_TRANSCODED_BYTES + 1, type: 'image/jpeg' } as Blob;
    toBlob.mockImplementationOnce((cb) => cb(oversizedPng)).mockImplementationOnce((cb) => cb(oversizedJpeg));
    expect(await prepareImageForUpload(original)).toEqual({ file: original, localPreviewUsable: false });
  });

  it('falls back to a default canvas size when a decoded SVG reports zero natural dimensions', async () => {
    vi.stubGlobal('Image', class {
      naturalWidth = 0;
      naturalHeight = 0;
      decode = imageDecode;
    });
    const svg = new File(['<svg viewBox="0 0 24 24"/>'], 'icon.svg', { type: 'image/svg+xml' });
    const result = await prepareImageForUpload(svg);
    expect(drawImage).toHaveBeenCalledWith(expect.objectContaining({ src: 'blob:svg-source' }), 0, 0, 1024, 1024);
    expect(result).toMatchObject({ file: { name: 'icon.png', type: 'image/png' }, localPreviewUsable: true });
  });

  it('refuses an SVG whose browser decode fails instead of falling back to raw SVG', async () => {
    imageDecode.mockRejectedValue(new Error('invalid SVG'));
    const corrupt = new File(['<svg'], 'corrupt.svg', { type: 'image/svg+xml' });
    await expect(prepareImageForUpload(corrupt)).rejects.toThrow(/corrupt\.svg.*SVG/i);
    expect(drawImage).not.toHaveBeenCalled();
    expect(URL.revokeObjectURL).toHaveBeenCalledExactlyOnceWith('blob:svg-source');
  });
});
