import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { AGENT_CATALOG } from '@lucidos/agent-catalog';
import { EMPTY_LANDING_LANE, enginePackaged, landingLane, preferences, RETIRED_SETTINGS_ANCHOR_IDS, settingsLinkView } from '../../store/store';
import { getSettingsSearchResults, findSettingsEntry, settingsLinkAnchor, settingsSearchEntryIds } from './searchIndex';
import { SYSTEM_ONE_PROVIDERS } from '../settings/judgmentBackend';

const platformMocks = vi.hoisted(() => ({ isIOS: false }));
vi.mock('../../utils/platform', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../utils/platform')>()),
  isIOS: () => platformMocks.isIOS,
}));

const originalInnerWidth = window.innerWidth;

function setViewportWidth(px: number): void {
  Object.defineProperty(window, 'innerWidth', { value: px, configurable: true, writable: true });
}

beforeEach(() => {
  preferences.value = { status: 'not-loaded' };
  enginePackaged.value = false;
});

afterEach(() => {
  setViewportWidth(originalInnerWidth);
  enginePackaged.value = false;
  platformMocks.isIOS = false;
});

describe('settings search: Thread Queue', () => {
  it('finds the queue by capacity and opens its System panel', () => {
    const results = getSettingsSearchResults('concurrency capacity', 50);
    expect(results.some((result) => result.id === 'thread-queue')).toBe(true);
    expect(findSettingsEntry('thread-queue')).toMatchObject({
      subview: 'thread-queue', path: 'Settings → System', label: 'Thread Queue',
    });
  });
});

describe('settings search: the per-parent worker limit', () => {
  it.each(['concurrent workers', 'workers per parent', 'children limit'])('finds the Thread Queue by "%s"', (query) => {
    const results = getSettingsSearchResults(query, 50);
    expect(results.some((result) => result.id === 'thread-queue')).toBe(true);
  });
});

describe('settings search: the lander rows', () => {
  afterEach(() => {
    landingLane.value = EMPTY_LANDING_LANE;
  });

  const ids = (query: string) => getSettingsSearchResults(query, 50).map((r) => r.id);

  it('finds Land changes, but not the retired Main check setting, where this workspace can land', () => {
    landingLane.value = { ...EMPTY_LANDING_LANE, lander_eligible: true };
    expect(ids('land changes')).toContain('coding-agents:landing');
    expect(findSettingsEntry('coding-agents:main-check')).toBeUndefined();
  });

  it('hides Land changes where the engine says this workspace never lands', () => {
    expect(ids('land changes')).not.toContain('coding-agents:landing');
  });
});

describe('settings search: the iOS-only Autocorrect row', () => {
  it('finds it on iPhone and iPad, by the symptom as well as the name', () => {
    platformMocks.isIOS = true;
    for (const query of ['autocorrect', 'send button', 'keyboard']) {
      const results = getSettingsSearchResults(query, 50);
      expect(results.some((r) => r.id === 'debugging:autocorrect'), query).toBe(true);
    }
  });

  it('hides it everywhere else, where the row does not render', () => {
    expect(getSettingsSearchResults('autocorrect', 50).some((r) => r.id === 'debugging:autocorrect')).toBe(false);
  });
});

describe('settings search — keyboard shortcuts', () => {
  it('finds a shortcut by its key combo typed with a space ("ctrl shift o")', () => {
    const results = getSettingsSearchResults('ctrl shift o', 20);
    expect(results.some((r) => r.id === 'shortcut:newThread')).toBe(true);
  });

  it('finds search by its familiar combo ("cmd k")', () => {
    const results = getSettingsSearchResults('cmd k', 20);
    expect(results.some((r) => r.id === 'shortcut:searchEverywhere')).toBe(true);
  });

  it('finds a shortcut by the plus form ("ctrl+shift+w")', () => {
    const results = getSettingsSearchResults('ctrl+shift+w', 20);
    expect(results.some((r) => r.id === 'shortcut:closeThread')).toBe(true);
  });

  it('finds the cheat sheet by name', () => {
    const results = getSettingsSearchResults('keyboard', 20);
    expect(results.some((r) => r.id === 'keyboard-shortcuts')).toBe(true);
  });

  it('resolves a synthesized shortcut entry to the keyboard-shortcuts subview', () => {
    const entry = findSettingsEntry('shortcut:searchEverywhere');
    expect(entry?.subview).toBe('keyboard-shortcuts');
  });

  it('reflects a custom binding in search (rebound search to ctrl+shift+p)', () => {
    preferences.value = { status: 'loaded', data: { keybindings: JSON.stringify({ searchEverywhere: 'mod+shift+p' }) } };
    expect(getSettingsSearchResults('ctrl shift p', 20).some((r) => r.id === 'shortcut:searchEverywhere')).toBe(true);
    expect(getSettingsSearchResults('ctrl k', 20).some((r) => r.id === 'shortcut:searchEverywhere')).toBe(false);
  });
});

describe('settings search: coding-agent names', () => {
  const coreEntries = [
    'intelligence',
    'permissions',
    'coding-agents',
    'coding-agents:intelligence',
    'permissions:coding-agent',
    'permissions:coding-agent-auto-answer',
  ];

  it.each(AGENT_CATALOG)('indexes $displayName explicitly in all six core entries', ({ displayName }) => {
    const escapedName = displayName.toLowerCase().replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const token = new RegExp(`\\b${escapedName}\\b`);
    for (const id of coreEntries) {
      expect(findSettingsEntry(id)?.keywords?.toLowerCase() ?? '', id).toMatch(token);
    }
  });

  it.each(AGENT_CATALOG)('returns all six core entries on the Settings tab for $displayName', ({ displayName }) => {
    const hits = getSettingsSearchResults(displayName.toLowerCase(), 50);
    expect(hits.map(hit => hit.id)).toEqual(expect.arrayContaining(coreEntries));
  });
});

describe('settings search — Permissions section', () => {
  it('finds the Command safety rows by name', () => {
    const guard = getSettingsSearchResults('command guard', 20);
    expect(guard.some((r) => r.id === 'command-safety:guard')).toBe(true);
    const judge = getSettingsSearchResults('judge model', 20);
    expect(judge.some((r) => r.id === 'models:command-judge')).toBe(true);
  });

  it('finds both allowlist editors by name', () => {
    expect(getSettingsSearchResults('lucidos agent permissions', 20).some((r) => r.id === 'permissions:lucidos')).toBe(true);
    for (const query of ['coding agent permissions', 'claude code permissions', 'codex permissions']) {
      expect(getSettingsSearchResults(query, 20).some((r) => r.id === 'permissions:coding-agent'), query).toBe(true);
    }
  });

  it('resolves a Command safety entry to the permissions subview with its anchor', () => {
    const entry = findSettingsEntry('command-safety:guard');
    expect(entry?.subview).toBe('permissions');
    expect(entry?.anchor).toBe('command-safety:guard');
  });

  it('resolves the allowlist editors to their anchors under the permissions subview', () => {
    expect(findSettingsEntry('permissions:lucidos')?.subview).toBe('permissions');
    expect(findSettingsEntry('permissions:lucidos')?.anchor).toBe('permissions:lucidos');
    expect(findSettingsEntry('permissions:coding-agent')?.anchor).toBe('permissions:coding-agent');
  });
});

describe('settings search — mobile-only rows', () => {
  it('hides the "Dynamic bars" mobile row from search on a desktop viewport', () => {
    setViewportWidth(1280);
    const results = getSettingsSearchResults('dynamic bars', 20);
    expect(results.some((r) => r.id === 'appearance:mobile-dynamic-bars')).toBe(false);
    expect(getSettingsSearchResults('mobile', 20).some((r) => r.id === 'appearance:mobile')).toBe(false);
  });

  it('surfaces the "Dynamic bars" mobile row in search on a mobile viewport', () => {
    setViewportWidth(375);
    const results = getSettingsSearchResults('dynamic bars', 20);
    expect(results.some((r) => r.id === 'appearance:mobile-dynamic-bars')).toBe(true);
    const byOldName = getSettingsSearchResults('keep header visible', 20);
    expect(byOldName.some((r) => r.id === 'appearance:mobile-dynamic-bars')).toBe(true);
  });

  it('keeps the entry resolvable by id regardless of viewport (navigation by recents)', () => {
    setViewportWidth(1280);
    expect(findSettingsEntry('appearance:mobile-dynamic-bars')?.subview).toBe('appearance');
  });
});

describe('settings search — System section', () => {
  it('finds the System page and its connection details', () => {
    expect(getSettingsSearchResults('system', 20).some((r) => r.id === 'system')).toBe(true);
    expect(getSettingsSearchResults('api url', 20).some((r) => r.id === 'system:connection')).toBe(true);
  });

  it('places Backup, Memory, and Disk Usage under the System breadcrumb', () => {
    expect(findSettingsEntry('backup')?.path).toBe('Settings → System');
    expect(findSettingsEntry('memory')?.path).toBe('Settings → System');
    expect(findSettingsEntry('disk-usage')?.path).toBe('Settings → System');
  });

  it('resolves maintenance to Overview, the page that renders it', () => {
    const entry = findSettingsEntry('system:maintenance');
    expect(entry?.subview).toBe('system-overview');
    expect(entry?.anchor).toBe('system:maintenance');
  });

  it('never puts the System submenu above the sub-page the user named', () => {
    for (const [query, id] of [
      ['backup', 'backup'],
      ['memory', 'memory'],
      ['disk usage', 'disk-usage'],
      ['environment variables', 'environment-variables'],
      ['debugging', 'debugging'],
      ['release notices', 'release-notices'],
      ['uptime', 'system-overview'],
    ] as const) {
      expect(getSettingsSearchResults(query, 5)[0]?.id, `"${query}" must lead with ${id}`).toBe(id);
    }
  });
});

describe('settings search: packaged-only rows', () => {
  it('hides the Debugging "Restart engine" row from search on a dev install', () => {
    enginePackaged.value = false;
    expect(getSettingsSearchResults('restart engine', 20).some((r) => r.id === 'debugging:restart-engine')).toBe(false);
  });

  it('surfaces the Debugging "Restart engine" row on a packaged install', () => {
    enginePackaged.value = true;
    expect(getSettingsSearchResults('restart engine', 20).some((r) => r.id === 'debugging:restart-engine')).toBe(true);
  });

  it('keeps the entry resolvable by id regardless of mode (navigation by recents)', () => {
    enginePackaged.value = false;
    const entry = findSettingsEntry('debugging:restart-engine');
    expect(entry?.subview).toBe('debugging');
    expect(entry?.anchor).toBe('debugging:restart-engine');
  });
});

describe('settings search: the Access Other addresses row', () => {
  it('is offered in a plain browser, where the section now renders', () => {
    enginePackaged.value = false;
    const hits = getSettingsSearchResults('connect url', 20);
    expect(hits.some((r) => r.id === 'access:addresses')).toBe(true);
  });

  it('is findable by the word the user is actually after', () => {
    enginePackaged.value = false;
    expect(getSettingsSearchResults('magicdns', 20).some((r) => r.id === 'access:addresses')).toBe(true);
    expect(getSettingsSearchResults('tailnet', 20).some((r) => r.id === 'access:addresses')).toBe(true);
  });

  it('resolves to the Access subview and its anchor', () => {
    const entry = findSettingsEntry('access:addresses');
    expect(entry?.subview).toBe('access');
    expect(entry?.anchor).toBe('access:addresses');
  });
});

describe('settings search: the Paired devices row', () => {
  it('resolves to the Devices subview and its anchor', () => {
    const entry = findSettingsEntry('devices:paired');
    expect(entry?.subview).toBe('devices');
    expect(entry?.anchor).toBe('devices:list');
  });

  it('is findable by the word the user is actually after', async () => {
    const stub = document.querySelector;
    (document as unknown as { querySelector: (s: string) => unknown }).querySelector = (s) =>
      s === 'base' ? { getAttribute: () => '/dev/' } : null;
    vi.resetModules();
    try {
      const { getSettingsSearchResults: search } = await import('./searchIndex');
      expect(search('revoke', 20).some((r) => r.id === 'devices:paired')).toBe(true);
      expect(search('paired', 20).some((r) => r.id === 'devices:paired')).toBe(true);
    } finally {
      (document as unknown as { querySelector: unknown }).querySelector = stub;
      vi.resetModules();
    }
  });

  it('is withheld where no row can carry a Revoke button', () => {
    expect(getSettingsSearchResults('revoke', 20).some((r) => r.id === 'devices:paired'))
      .toBe(false);
  });
});

describe('settings search: the In-app toasts row', () => {
  it('resolves to the Appearance subview and its anchor', () => {
    const entry = findSettingsEntry('appearance:in-app-toasts');
    expect(entry?.subview).toBe('appearance');
    expect(entry?.anchor).toBe('appearance:in-app-toasts');
  });

  it.each(['toast', 'banner', 'popup', 'distracting'])(
    'is found by "%s", not only by the canonical word',
    (term) => {
      const hit = getSettingsSearchResults(term, 20)
        .some((r) => r.id === 'appearance:in-app-toasts');
      expect(hit).toBe(true);
    },
  );
});

describe('settings search: the Voice section', () => {
  it('puts Models → Voice first for "voice"', () => {
    const top = getSettingsSearchResults('voice', 20)[0];
    expect(top?.id).toBe('models:voice');
    expect(top?.subtitle).toBe('Settings → Models');
  });

  it.each(['talker', 'transcriber', 'spoken voice', 'resident context', 'speech'])(
    'finds a Voice row by "%s"',
    (term) => {
      const hits = getSettingsSearchResults(term, 20).map((r) => r.id);
      expect(hits.some((id) => id.startsWith('models:voice'))).toBe(true);
    },
  );

  it.each(['models:voice-talker', 'models:voice-transcriber', 'models:voice-talker-voice', 'models:voice-resident-sections'])(
    'lands %s on the switch row, which always renders',
    (id) => {
      expect(findSettingsEntry(id)?.anchor).toBe('models:voice-enabled');
    },
  );
});

describe('settings search: rows gated on state', () => {
  const found = (query: string, id: string) =>
    getSettingsSearchResults(query, 50).some((r) => r.id === id);

  it('offers Summary compaction only under the Tree memory module, where it renders', () => {
    preferences.value = { status: 'loaded', data: { memory_module: 'classic' } };
    expect(found('summary compaction', 'models:summary-compaction')).toBe(false);
    preferences.value = { status: 'loaded', data: { memory_module: 'tree' } };
    expect(found('summary compaction', 'models:summary-compaction')).toBe(true);
  });

  it('offers Style overrides only while the style remote has tuned something', () => {
    expect(found('style overrides', 'appearance:style-overrides')).toBe(false);
    preferences.value = { status: 'loaded', data: { style_overrides: JSON.stringify({ '--accent': 'red' }) } };
    expect(found('style overrides', 'appearance:style-overrides')).toBe(true);
  });
});

describe('settings search: ranked before the cut', () => {
  it('puts a label hit first, even one the index lists last', () => {
    expect(getSettingsSearchResults('settings', 5)[0]?.id).toBe('shortcut:openSettings');
  });

  it('lists a label hit above a keyword-only hit', () => {
    const ids = getSettingsSearchResults('theme', 50).map((r) => r.id);
    expect(ids[0]).toBe('appearance:theme');
    expect(ids.indexOf('appearance:theme')).toBeLessThan(ids.indexOf('appearance'));
    expect(getSettingsSearchResults('theme', 1).map(result => result.id)).toEqual(['appearance:theme']);
  });
});

describe('settingsLinkAnchor', () => {
  it('lands Cache cards on the header that survives turning keep-alive off', () => {
    expect(settingsLinkAnchor('models', 'models:cache-cards')).toBe('models:cache-keep-alive');
  });

  it.each(Object.values(SYSTEM_ONE_PROVIDERS))('lands $label In use by on its provider header', ({ id, anchor }) => {
    expect(settingsLinkAnchor('providers', `providers:${id}-usage`)).toBe(anchor);
  });

  it('lands every full indexed anchor without adding a view prefix', () => {
    for (const id of settingsSearchEntryIds()) {
      const entry = findSettingsEntry(id)!;
      if (!entry.anchor) continue;
      expect(settingsLinkAnchor(entry.subview, entry.anchor), id).toBe(entry.anchor);
    }
  });

  it('resolves a full row id inside a fold to its ancestor', () => {
    expect(settingsLinkAnchor('providers', 'providers:vertex-region')).toBe('providers:vertex');
  });

  it('resolves a fragment on a page whose anchors carry another prefix', () => {
    expect(settingsLinkAnchor('permissions', 'guard')).toBe('command-safety:guard');
  });

  it('lands a row inside a fold on the ancestor its entry names', () => {
    expect(settingsLinkAnchor('providers', 'vertex-region')).toBe('providers:vertex');
  });

  it('resolves retired full anchors before finding their landing row', () => {
    expect(settingsLinkAnchor('providers', 'models:vertex-ai')).toBe('providers:vertex');
    expect(settingsLinkAnchor('providers', 'models:region')).toBe('providers:vertex');
  });

  it('opens each retired anchor on the page whose row now holds it', () => {
    const indexed = RETIRED_SETTINGS_ANCHOR_IDS.filter(id => findSettingsEntry(id) !== undefined);
    expect(indexed).toContain('access:network');
    for (const id of indexed) {
      expect({ id, view: settingsLinkView('main', id) }).toEqual({ id, view: findSettingsEntry(id)?.subview });
    }
  });

  it('preserves unknown full anchors without adding a prefix', () => {
    expect(settingsLinkAnchor('providers', 'old:no-such-row')).toBe('old:no-such-row');
  });

  it('keeps <view>:<fragment> for a fragment the index lacks', () => {
    expect(settingsLinkAnchor('providers', 'no-such-row')).toBe('providers:no-such-row');
  });
});
