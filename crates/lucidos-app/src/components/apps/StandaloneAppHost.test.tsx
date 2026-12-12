// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const dismissBootSplashMock = vi.fn();
const installRestoreRuntimeMock = vi.fn();
const connectThreadEventsMock = vi.fn();
const disconnectThreadEventsMock = vi.fn();
const loadPreferencesMock = vi.fn(async () => {});
const stopBridge = vi.fn();
const stopFrameMessages = vi.fn();
const stopKeybindings = vi.fn();
const stopExternalLinks = vi.fn();
const startFrameCapabilityRenewalMock = vi.fn();
const stopFrameCapabilityRenewalMock = vi.fn();

vi.mock('../../utils/bootSplash', () => ({
  dismissBootSplash: () => dismissBootSplashMock(),
}));

vi.mock('../../store/restoreRuntime', () => ({
  installRestoreRuntime: () => installRestoreRuntimeMock(),
}));

vi.mock('../../store/actions/thread-stream', () => ({
  connectThreadEvents: () => connectThreadEventsMock(),
  disconnectThreadEvents: () => disconnectThreadEventsMock(),
}));

vi.mock('../../store/actions/preferences', () => ({
  loadPreferences: () => loadPreferencesMock(),
}));

vi.mock('../../store/actions/app-bridge', () => ({
  installAppBridge: () => stopBridge,
}));

vi.mock('../../store/actions/app-frame-messages', () => ({
  installAppFrameMessages: () => stopFrameMessages,
}));

vi.mock('../../store/actions/app-keybindings', () => ({
  installAppKeybindingsSync: () => stopKeybindings,
}));

vi.mock('../../store/actions/app-external-links', () => ({
  installAppExternalLinksSync: () => stopExternalLinks,
}));

vi.mock('../../store/actions/frame-capability', () => ({
  startFrameCapabilityRenewal: () => startFrameCapabilityRenewalMock(),
  stopFrameCapabilityRenewal: () => stopFrameCapabilityRenewalMock(),
}));

vi.mock('./AppFrame', () => ({
  AppFrame: ({ src }: { src: string }) => <iframe data-testid="standalone-iframe" src={src} />,
}));

import { StandaloneAppHost } from './StandaloneAppHost';

describe('StandaloneAppHost', () => {
  let container: HTMLDivElement;

  beforeEach(() => {
    container = document.createElement('div');
    document.body.appendChild(container);
    vi.clearAllMocks();
  });

  afterEach(() => {
    render(null, container);
    container.remove();
  });

  it('dismisses the boot splash and connects workspace event stream and bridge', async () => {
    render(<StandaloneAppHost appId="demo-app" />, container);

    await vi.waitFor(() => {
      expect(dismissBootSplashMock).toHaveBeenCalledTimes(1);
    });
    expect(installRestoreRuntimeMock).toHaveBeenCalledTimes(1);
    expect(connectThreadEventsMock).toHaveBeenCalledTimes(1);
    expect(loadPreferencesMock).toHaveBeenCalledTimes(1);
    expect(startFrameCapabilityRenewalMock).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[data-role="standalone-app-host"]')?.getAttribute('data-app-id')).toBe('demo-app');

    render(null, container);

    await vi.waitFor(() => {
      expect(disconnectThreadEventsMock).toHaveBeenCalledTimes(1);
    });
    expect(stopFrameCapabilityRenewalMock).toHaveBeenCalledTimes(1);
    expect(stopBridge).toHaveBeenCalledTimes(1);
    expect(stopFrameMessages).toHaveBeenCalledTimes(1);
    expect(stopKeybindings).toHaveBeenCalledTimes(1);
    expect(stopExternalLinks).toHaveBeenCalledTimes(1);
  });
});
