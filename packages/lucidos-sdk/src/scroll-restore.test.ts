// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { installScrollMemory, scrollKey } from './scroll';

it('restores below the fold when late content grows the page without a resize event', async () => {
  const originalUrl = location.href;
  history.replaceState(null, '', '/app/example/');
  sessionStorage.setItem(scrollKey('example'), '500');
  const root = document.documentElement;
  const scrollHeight = vi.spyOn(root, 'scrollHeight', 'get').mockReturnValue(0);
  const scrollTo = vi.spyOn(window, 'scrollTo').mockImplementation(() => {});
  const cleanup = installScrollMemory();
  const content = document.createElement('div');
  try {
    expect(scrollTo).not.toHaveBeenCalled();
    scrollHeight.mockReturnValue(root.clientHeight + 1_000);
    document.body.appendChild(content);
    await Promise.resolve();
    expect(scrollTo).toHaveBeenCalledExactlyOnceWith(0, 500);
  } finally {
    cleanup();
    content.remove();
    scrollHeight.mockRestore();
    scrollTo.mockRestore();
    sessionStorage.removeItem(scrollKey('example'));
    history.replaceState(null, '', originalUrl);
  }
});
