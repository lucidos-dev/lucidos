
import { showToast } from '../store/store';
import { clipboardAbilities } from './platform';
import { inRun, onRunEnd, runFetch } from '../store/workspaceRun';

const NO_CLIPBOARD = 'No clipboard access on this address.';

function reportManualCopy(): void {
  showToast(`${NO_CLIPBOARD} Select the text and copy it by hand.`, 'error');
}

export function clipboardOrReport(): Clipboard | null {
  const clipboard = navigator.clipboard;
  if (clipboard) return clipboard;
  reportManualCopy();
  return null;
}

function copyWithSelection(text: string): boolean {
  if (typeof document.execCommand !== 'function') return false;
  const previous = document.activeElement;
  const field = document.createElement('textarea');
  field.value = text;
  field.readOnly = true;
  field.tabIndex = -1;
  Object.assign(field.style, { position: 'fixed', inset: '0 auto auto 0', opacity: '0' });
  document.body.append(field);
  try {
    field.focus({ preventScroll: true });
    field.select();
    return document.execCommand('copy');
  } catch {
    return false;
  } finally {
    field.remove();
    if (previous instanceof HTMLElement) previous.focus({ preventScroll: true });
  }
}

export function copyToClipboard(text: string, copied = 'Copied to clipboard'): void | Promise<void> {
  const clipboard = navigator.clipboard;
  if (!clipboard?.writeText) {
    if (copyWithSelection(text)) showToast(copied, 'success');
    else reportManualCopy();
    return;
  }
  return inRun(clipboard.writeText(text)).then(
    () => showToast(copied, 'success'),
    () => showToast('Failed to copy', 'error'),
  );
}

const PNG = 'image/png';

export async function fetchImageAsPng(src: string): Promise<Blob> {
  const response = await runFetch(src);
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const blob = await inRun(response.blob());
  return blob.type === PNG ? blob : redrawAsPng(blob);
}

async function redrawAsPng(blob: Blob): Promise<Blob> {
  const url = URL.createObjectURL(blob);
  const stopOnEnd = onRunEnd(() => URL.revokeObjectURL(url));
  try {
    const img = new Image();
    img.src = url;
    await inRun(img.decode());
    if (!img.naturalWidth || !img.naturalHeight) throw new Error('the image has no size');
    const canvas = document.createElement('canvas');
    canvas.width = img.naturalWidth;
    canvas.height = img.naturalHeight;
    canvas.getContext('2d')?.drawImage(img, 0, 0);
    return await inRun(new Promise<Blob>((resolve, reject) => {
      canvas.toBlob((png) => (png ? resolve(png) : reject(new Error('the canvas gave no PNG'))), PNG);
    }));
  } finally {
    stopOnEnd();
    URL.revokeObjectURL(url);
  }
}

export function copyImageToClipboard(src: string): void {
  if (!clipboardAbilities().copyImage) {
    showToast(NO_CLIPBOARD, 'error');
    return;
  }
  const png = fetchImageAsPng(src);
  png.catch(() => {});
  const failed = (err: unknown) =>
    showToast(`Failed to copy image: ${err instanceof Error ? err.message : String(err)}`, 'error');
  let item: ClipboardItem;
  try {
    item = new ClipboardItem({ [PNG]: png });
  } catch (err) {
    failed(err);
    return;
  }
  inRun(navigator.clipboard.write([item])).then(
    () => showToast('Image copied', 'success'),
    (err) => png.then(() => failed(err), failed),
  );
}
