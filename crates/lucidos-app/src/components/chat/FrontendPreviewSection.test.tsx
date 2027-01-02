// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { FrontendPreviewSection } from './FrontendPreviewSection';
import { frontendPreview } from '../../store/actions/frontend-preview';
import { installGlobalClick } from '../../store/globalClick';
import { openUrl } from '../../store/actions/artifacts';
import { isIOSPwa, isTauri } from '../../utils/platform';

const { replaced } = vi.hoisted(() => ({ replaced: vi.fn<(href: string) => void>() }));

vi.mock('../../utils/platform', async (importActual) => ({
  ...await importActual<typeof import('../../utils/platform')>(),
  isTauri: vi.fn(() => false),
  isIOSPwa: vi.fn(() => false),
}));
vi.mock('../../store/actions/artifacts', async (importActual) => ({
  ...await importActual<typeof import('../../store/actions/artifacts')>(),
  openUrl: vi.fn(),
}));
vi.mock('../../utils/documentNavigation', async (importActual) => ({
  ...await importActual<typeof import('../../utils/documentNavigation')>(),
  replaceOnPlainClick: (href: string) => (e: MouseEvent) => {
    e.preventDefault();
    replaced(href);
  },
}));

const host = document.createElement('div');
afterEach(() => {
  act(() => render(null, host));
  frontendPreview.value = { status: 'not-loaded' };
  host.remove();
  vi.clearAllMocks();
});

it.each([
  { client: 'a browser', desktop: false, homeScreen: false, target: '_blank' },
  { client: 'the desktop app', desktop: true, homeScreen: false, target: '_self' },
  { client: 'the iOS home-screen app', desktop: false, homeScreen: true, target: '_self' },
])('opens on the reached origin in $client', ({ desktop, homeScreen, target }) => {
  vi.mocked(isTauri).mockReturnValue(desktop);
  vi.mocked(isIOSPwa).mockReturnValue(homeScreen);
  const path = '/~preview/0123456789abcdef/demo/';
  frontendPreview.value = { status: 'loaded', data: { running: true, thread_id: 'example-thread', path } };
  act(() => render(<FrontendPreviewSection threadId="example-thread" />, host));
  const link = host.querySelector('a')!;
  expect(link.href).toBe(`${location.origin}${path}#thread=example-thread`);
  expect(link.target).toBe(target);
});

it.each([
  { client: 'a browser', desktop: false, homeScreen: false, inPlace: false },
  { client: 'the desktop app', desktop: true, homeScreen: false, inPlace: false },
  { client: 'the iOS home-screen app', desktop: false, homeScreen: true, inPlace: true },
])('a tap in $client replaces the document: $inPlace', ({ desktop, homeScreen, inPlace }) => {
  vi.mocked(isTauri).mockReturnValue(desktop);
  vi.mocked(isIOSPwa).mockReturnValue(homeScreen);
  const path = '/~preview/0123456789abcdef/demo/';
  frontendPreview.value = { status: 'loaded', data: { running: true, thread_id: 'example-thread', path } };
  document.body.append(host);
  const uninstallClick = installGlobalClick();
  try {
    act(() => render(<FrontendPreviewSection threadId="example-thread" />, host));
    const link = host.querySelector('a')!;
    link.click();
    expect(vi.mocked(openUrl).mock.calls).toEqual(inPlace ? [] : [[link.href]]);
    expect(replaced.mock.calls).toEqual(inPlace ? [[link.href]] : []);
  } finally {
    uninstallClick();
  }
});
