// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { installAppFrameMessages } from './app-frame-messages';
import { handlerBody, stripComments } from '../__tests__/sourceScan';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const SOURCE = resolve(here, 'app-frame-messages.ts');

const chrome = vi.hoisted(() => ({
  available: false,
  fullscreenOwner: false,
  knownFrame: false,
  open: vi.fn(),
}));
vi.mock('../appFullscreenHost', () => ({
  syncAppFullscreenHost: () => { chrome.available = chrome.fullscreenOwner; },
}));
vi.mock('../store', () => ({ showConfirm: vi.fn(), showPrompt: vi.fn() }));
vi.mock('../../utils/appFrame', () => ({ isKnownAppFrame: () => chrome.knownFrame }));
vi.mock('./filePreviewModal', () => ({
  openFilePreviewModal: chrome.open,
  filePreviewRequestError: () => null,
  filePreviewBlockedReason: () => chrome.available ? null : 'Host controls are unavailable',
}));
vi.mock('./app-toast-bridge', () => ({ handleAppToastMessage: vi.fn() }));
vi.mock('./app-pull-bridge', () => ({ handleAppPullMessage: vi.fn() }));
vi.mock('./app-ready-bridge', () => ({ handleAppReadyMessage: vi.fn() }));
vi.mock('./widget-frame-bridge', () => ({ handleWidgetFrameMessage: vi.fn() }));
vi.mock('./app-sound-bridge', () => ({ handleAppSoundMessage: vi.fn(), watchShellSound: () => () => {} }));

it('seeds each newly loaded app frame with the host appearance, link policy, and keybindings', () => {
  const src = readFileSync(resolve(here, '../../components/apps/AppFrame.tsx'), 'utf8');
  const onLoad = handlerBody(src, 'onLoad={(e) =>');
  for (const push of ['pushAppearanceToFrame', 'pushExternalLinksToFrame', 'pushKeybindingsToFrame']) {
    expect(onLoad).toContain(`${push}(e.currentTarget as HTMLIFrameElement)`);
  }
});

it('checks current fullscreen ownership and replies on the preview decision, not on dismissal', () => {
  const stop = installAppFrameMessages();
  const frame = document.body.appendChild(document.createElement('iframe'));
  const source = frame.contentWindow!;
  const reply = vi.spyOn(source, 'postMessage').mockImplementation(() => {});
  const request = (id: string) => window.dispatchEvent(new MessageEvent('message', {
    source,
    data: { id, type: 'lucidos:ui:preview-file', payload: { file_path: 'artifacts/readme.md' } },
  }));
  try {
    chrome.available = false;
    chrome.fullscreenOwner = true;
    chrome.knownFrame = false;
    chrome.open.mockClear();
    request('nested');
    expect(chrome.open).not.toHaveBeenCalled();
    expect(reply).not.toHaveBeenCalled();

    chrome.knownFrame = true;
    request('entered');
    expect(chrome.open).toHaveBeenCalledTimes(1);
    expect(reply).toHaveBeenLastCalledWith(expect.objectContaining({
      type: 'lucidos:ui:preview-file:result', id: 'entered', ok: true,
    }), '*');

    chrome.fullscreenOwner = false;
    request('left');
    expect(chrome.open).toHaveBeenCalledTimes(1);
    expect(reply).toHaveBeenLastCalledWith(expect.objectContaining({
      type: 'lucidos:ui:preview-file:result', id: 'left', ok: false,
    }), '*');
  } finally {
    reply.mockRestore();
    frame.remove();
    stop();
  }
});

describe('app frame toast bridge wiring', () => {
  const src = stripComments(readFileSync(SOURCE, 'utf8'));
  const body = handlerBody(src, 'function onAppFrameMessage(');

  it('admits the dismiss message type past the allow-list', () => {
    expect(body, 'a type missing from the allow-list never reaches any branch')
      .toContain(`data.type !== 'lucidos:ui:dismissToast'`);
  });

  it('routes the toast bridge BEFORE the message guard that would swallow a dismiss', () => {
    const bridgeAt = body.indexOf('handleAppToastMessage(');
    const guardAt = body.indexOf(`typeof payload.message !== 'string'`);
    expect(bridgeAt, 'the toast bridge must be wired into the handler').toBeGreaterThan(-1);
    expect(guardAt).toBeGreaterThan(-1);
    expect(guardAt, 'a dismiss carries no message, so the guard must come second').toBeGreaterThan(bridgeAt);
  });

  it('keeps the frame-authenticity check ahead of both', () => {
    const frameAt = body.indexOf('isKnownAppFrame(source)');
    expect(frameAt).toBeGreaterThan(-1);
    expect(body.indexOf('handleAppToastMessage(')).toBeGreaterThan(frameAt);
  });
});
