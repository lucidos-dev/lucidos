import { afterEach, describe, it, expect, vi } from 'vitest';
import { postClientLog } from './clientLog';
import { classifyStartup, reportStartupKind } from './liveness';

vi.mock('./clientLog', () => {
  const postClientLog = vi.fn();
  return { postClientLog, postHomeClientLog: postClientLog };
});

describe('startup navigation telemetry', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.clearAllMocks();
  });

  it('records a picker resume without sending referrer or picker query values', async () => {
    vi.stubGlobal('document', { referrer: 'https://gateway.example/~/?pair=12345678#token' });
    vi.stubGlobal('window', {
      __lucidosPickerResumeFrom: '/~/?',
      location: new URL('https://gateway.example/work@peer/'),
    });
    await reportStartupKind();
    expect(postClientLog).toHaveBeenCalledWith('lifecycle', 'startup', expect.objectContaining({
      referrer: 'picker',
      from_picker_resume: '/~/?',
      landing_search: '',
    }));
  });

  it.each([
    ['https://gateway.example/private-workspace/?key=value', 'same-origin'],
    ['https://gateway.example/~/index.html', 'picker'],
    ['https://gateway.example:8443/~/', 'external'],
    ['not a URL', ''],
  ])('classifies referrer %s without sending the URL or inferring a redirect', async (referrer, category) => {
    vi.stubGlobal('document', { referrer });
    vi.stubGlobal('window', { location: new URL('https://gateway.example/work@peer/') });
    await reportStartupKind();
    expect(postClientLog).toHaveBeenCalledWith('lifecycle', 'startup', expect.objectContaining({
      referrer: category,
      from_picker_resume: '',
    }));
  });

  it('reports absent navigation signals as empty strings outside a browser', async () => {
    await reportStartupKind();
    expect(postClientLog).toHaveBeenCalledWith('lifecycle', 'startup', expect.objectContaining({
      referrer: '',
      from_picker_resume: '',
    }));
  });
});

describe('classifyStartup', () => {
  const base = {
    deadMs: null as number | null,
    cleanClose: false,
    navType: 'navigate',
    isIOSPwa: true,
  };

  it('returns cold when there is no prior heartbeat', () => {
    expect(classifyStartup({ ...base, deadMs: null })).toBe('cold');
  });

  it('returns cold when the dead time exceeds 30 minutes', () => {
    expect(classifyStartup({ ...base, deadMs: 31 * 60 * 1000 })).toBe('cold');
  });

  it('returns reload_clean when pagehide fired and nav type is reload', () => {
    expect(
      classifyStartup({ ...base, deadMs: 1000, cleanClose: true, navType: 'reload' }),
    ).toBe('reload_clean');
  });

  it('returns nav_clean when pagehide fired and nav type is not reload', () => {
    expect(
      classifyStartup({ ...base, deadMs: 5000, cleanClose: true, navType: 'navigate' }),
    ).toBe('nav_clean');
  });

  it('returns likely_crash on iOS PWA with a short dead window and no clean close', () => {
    expect(
      classifyStartup({ ...base, deadMs: 3000, cleanClose: false, isIOSPwa: true }),
    ).toBe('likely_crash');
  });

  it('does not flag non-iOS-PWA short dead windows as crash', () => {
    expect(
      classifyStartup({ ...base, deadMs: 3000, cleanClose: false, isIOSPwa: false }),
    ).toBe('bg_resume');
  });

  it('returns bg_resume for longer iOS-PWA dead windows without clean close', () => {
    expect(
      classifyStartup({ ...base, deadMs: 60_000, cleanClose: false, isIOSPwa: true }),
    ).toBe('bg_resume');
  });

  it('treats the crash threshold boundary as crash on iOS PWA', () => {
    expect(
      classifyStartup({ ...base, deadMs: 7_000, cleanClose: false, isIOSPwa: true }),
    ).toBe('likely_crash');
  });

  it('treats one millisecond past the crash threshold as bg_resume', () => {
    expect(
      classifyStartup({ ...base, deadMs: 7_001, cleanClose: false, isIOSPwa: true }),
    ).toBe('bg_resume');
  });
});
