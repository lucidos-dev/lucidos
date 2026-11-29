import { afterEach, describe, expect, it, vi } from 'vitest';

describe('COPY_ID_NONCE', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.resetModules();
  });

  it('mints a fresh 16-hex-character nonce per module load via crypto.getRandomValues', async () => {
    const getRandomValuesSpy = vi.spyOn(crypto, 'getRandomValues');

    vi.resetModules();
    const first = (await import('./markdownMarkers')).COPY_ID_NONCE;
    vi.resetModules();
    const second = (await import('./markdownMarkers')).COPY_ID_NONCE;

    expect(first).toMatch(/^[0-9a-f]{16}$/);
    expect(second).toMatch(/^[0-9a-f]{16}$/);
    expect(first).not.toBe(second);
    expect(getRandomValuesSpy).toHaveBeenCalledTimes(2);
  });
});
