import { expect, it, vi } from 'vitest';
import { setAppFrameHash } from '../iframeNav';

vi.mock('../appFrameSandbox', () => ({ APP_FRAME_ISOLATED: false }));

it('replaces the full frame URL, preserving its document and query', () => {
  const location = {
    href: 'https://example.test/workspace/app/report?view=week#old',
    hash: '#old',
    replace: vi.fn(),
  };
  const iframe = { contentWindow: { location } } as unknown as HTMLIFrameElement;

  expect(setAppFrameHash(iframe, 'new')).toBe(true);
  expect(location.replace).toHaveBeenCalledExactlyOnceWith('https://example.test/workspace/app/report?view=week#new');
  expect(location.hash).toBe('#old');
});
