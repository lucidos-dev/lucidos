// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { PromptInput } from '../PromptInput';
import { attachImageToActiveDraft } from '../attachToDraft';

vi.mock('../attachToDraft', async (importOriginal) => ({
  ...await importOriginal<typeof import('../attachToDraft')>(),
  attachImageToActiveDraft: vi.fn(async () => {}),
}));

let host: HTMLDivElement;

function pasteFile(file: File, listedIn: 'items' | 'files'): Event {
  const event = new Event('paste', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', {
    value: {
      items: listedIn === 'items' ? [{ kind: 'file', type: file.type, getAsFile: () => file }] : [],
      files: listedIn === 'files' ? [file] : [],
    },
  });
  host.querySelector('textarea[data-role="prompt-input"]')!.dispatchEvent(event);
  return event;
}

describe('PromptInput attachment entry points', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      unobserve() {}
      disconnect() {}
    });
    vi.stubGlobal('CSS', { supports: () => false });
    vi.stubGlobal('requestAnimationFrame', () => 0);
    Object.defineProperty(document, 'fonts', {
      value: { addEventListener: () => {}, removeEventListener: () => {} },
      configurable: true,
    });
    host = document.createElement('div');
    document.body.appendChild(host);
    act(() => render(<PromptInput />, host));
  });

  afterEach(() => {
    act(() => render(null, host));
    host.remove();
    vi.unstubAllGlobals();
  });

  it.each([
    ['icon.svg', '', 'items'],
    ['photo.heic', '', 'files'],
    ['scan.pdf', 'application/pdf', 'items'],
  ] as const)('routes pasted %s (%s) to attachment checks', (name, type, listedIn) => {
    const file = new File(['contents'], name, { type });
    expect(pasteFile(file, listedIn).defaultPrevented).toBe(true);
    expect(attachImageToActiveDraft).toHaveBeenCalledExactlyOnceWith(file);
  });

  it.each(['Makefile', 'data.xyz'] as const)('leaves empty-MIME non-image paste %s to default text paste', (name) => {
    const file = new File(['contents'], name, { type: '' });
    expect(pasteFile(file, 'items').defaultPrevented).toBe(false);
    expect(attachImageToActiveDraft).not.toHaveBeenCalled();
  });

  it('prefers an image item over an earlier PDF item on the same clipboard', () => {
    const pdf = new File(['%PDF-1.7'], 'slide.pdf', { type: 'application/pdf' });
    const png = new File(['png'], 'slide.png', { type: 'image/png' });
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: {
        items: [
          { kind: 'file', type: pdf.type, getAsFile: () => pdf },
          { kind: 'file', type: png.type, getAsFile: () => png },
        ],
        files: [],
      },
    });
    host.querySelector('textarea[data-role="prompt-input"]')!.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
    expect(attachImageToActiveDraft).toHaveBeenCalledExactlyOnceWith(png);
  });

  it('advertises explicit image extensions and routes empty-MIME picks', () => {
    const picker = host.querySelector<HTMLInputElement>('input[type="file"]')!;
    expect(picker.accept.split(',')).toEqual(expect.arrayContaining([
      'image/*', '.heic', '.heif', '.tiff', '.tif', '.bmp', '.ico', '.avif', '.svg',
    ]));
    const file = new File(['contents'], 'photo.avif');
    Object.defineProperty(picker, 'files', { value: [file] });
    picker.dispatchEvent(new Event('change', { bubbles: true }));
    expect(attachImageToActiveDraft).toHaveBeenCalledExactlyOnceWith(file);
  });
});
