import { afterEach, describe, expect, it, vi } from 'vitest';
import { openNewTab } from './newTab';

describe('openNewTab', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('opens without noopener so the return value reports blocks and named tabs reuse', () => {
    const popup = { closed: false, opener: { marker: 'host' } };
    const open = vi.fn(() => popup);
    vi.stubGlobal('window', { open });

    expect(openNewTab('https://example.com')).toBe(true);
    expect(open).toHaveBeenCalledWith('https://example.com', '_blank');
    expect(popup.opener).toBeNull();
  });

  it('preserves opener for named targets so existing tabs are not modified', () => {
    const originalOpener = { marker: 'host' };
    const popup = { closed: false, opener: originalOpener };
    const open = vi.fn(() => popup);
    vi.stubGlobal('window', { open });

    expect(openNewTab('/demo/', 'lucidos-ws-demo')).toBe(true);
    expect(open).toHaveBeenCalledWith('/demo/', 'lucidos-ws-demo');
    expect(popup.opener).toBe(originalOpener);
  });

  it('reports false when window.open returns null or an already-closed window', () => {
    const open = vi.fn()
      .mockReturnValueOnce(null)
      .mockReturnValueOnce({ closed: true, opener: { marker: 'host' } });
    vi.stubGlobal('window', { open });

    expect(openNewTab('https://example.com')).toBe(false);
    expect(openNewTab('https://example.com')).toBe(false);
  });
});
