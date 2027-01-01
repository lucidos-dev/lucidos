import { describe, it, expect } from 'vitest';
import {
  SHORTCUT_DEFS,
  shortcutDef,
  normalizeKey,
  eventToBinding,
  matchesEvent,
  serializeBinding,
  parseBinding,
  formatBinding,
  formatMenuAccelerator,
  isBindableChord,
  bindingsEqual,
  bindingSearchText,
  type Binding,
} from './shortcuts';
import { SHORTCUT_MATCH_CASES } from '../../../../packages/lucidos-sdk/src/shortcutMatchCases';

type Evt = Parameters<typeof eventToBinding>[0];
function evt(over: Partial<Evt>): Evt {
  return { metaKey: false, ctrlKey: false, shiftKey: false, altKey: false, key: 'k', ...over };
}

describe('matchesEvent across keyboard layouts', () => {
  it.each(SHORTCUT_MATCH_CASES)('$name', ({ binding, event, matches }) => {
    expect(matchesEvent(event, binding)).toBe(matches);
  });
});

describe('eventToBinding on a layout where punctuation needs Shift', () => {
  it('records the character without Shift', () => {
    expect(eventToBinding(evt({ metaKey: true, shiftKey: true, key: '/', code: 'Digit7' })))
      .toEqual({ mod: true, shift: false, alt: false, key: '/' });
  });

  it('keeps Shift on a letter and a digit', () => {
    expect(eventToBinding(evt({ metaKey: true, shiftKey: true, key: 'K' })).shift).toBe(true);
    expect(eventToBinding(evt({ metaKey: true, shiftKey: true, key: '1' })).shift).toBe(true);
  });
});

describe('normalizeKey', () => {
  it('lowercases single chars and folds + to =', () => {
    expect(normalizeKey('O')).toBe('o');
    expect(normalizeKey('+')).toBe('=');
    expect(normalizeKey('Escape')).toBe('Escape');
  });
});

describe('eventToBinding / matchesEvent', () => {
  it('collapses Cmd or Ctrl into the mod modifier', () => {
    expect(eventToBinding(evt({ metaKey: true, key: 'k' }))).toEqual({ mod: true, shift: false, alt: false, key: 'k' });
    expect(eventToBinding(evt({ ctrlKey: true, key: 'k' }))).toEqual({ mod: true, shift: false, alt: false, key: 'k' });
  });

  it('Cmd+K and Ctrl+K both match a mod+k binding', () => {
    const b: Binding = { mod: true, shift: false, alt: false, key: 'k' };
    expect(matchesEvent(evt({ metaKey: true, key: 'k' }), b)).toBe(true);
    expect(matchesEvent(evt({ ctrlKey: true, key: 'k' }), b)).toBe(true);
  });

  it('does not match when shift differs or key differs', () => {
    const b: Binding = { mod: true, shift: false, alt: false, key: 'k' };
    expect(matchesEvent(evt({ ctrlKey: true, shiftKey: true, key: 'K' }), b)).toBe(false);
    expect(matchesEvent(evt({ ctrlKey: true, key: 'j' }), b)).toBe(false);
  });

  it('matches a shift chord with the uppercased key the browser reports', () => {
    const b: Binding = { mod: true, shift: true, alt: false, key: 'w' };
    expect(matchesEvent(evt({ ctrlKey: true, shiftKey: true, key: 'W' }), b)).toBe(true);
  });
});

describe('serializeBinding / parseBinding round-trip', () => {
  it('round-trips every default binding', () => {
    for (const def of SHORTCUT_DEFS) {
      const s = serializeBinding(def.defaultBinding);
      expect(parseBinding(s)).toEqual(def.defaultBinding);
    }
  });

  it('produces stable canonical strings', () => {
    expect(serializeBinding({ mod: true, shift: true, alt: false, key: 'o' })).toBe('mod+shift+o');
    expect(serializeBinding({ mod: true, shift: false, alt: false, key: '=' })).toBe('mod+=');
  });
});

describe('formatMenuAccelerator', () => {
  const b = (over: Partial<Binding>): Binding => ({ mod: false, shift: false, alt: false, key: 'k', ...over });

  it('picks the modifier formatBinding draws on a Mac', () => {
    for (const def of SHORTCUT_DEFS) {
      const accelerator = formatMenuAccelerator(def.defaultBinding);
      if (!accelerator || !def.defaultBinding.mod) continue;
      const glyph = formatBinding(def.defaultBinding, true)[0];
      expect(accelerator.startsWith(glyph === '⌃' ? 'Ctrl+' : 'Cmd+'), def.id).toBe(true);
    }
  });

  it('orders the modifiers and spells the key as the menu parses it', () => {
    expect(formatMenuAccelerator(shortcutDef('toggleThreadDrawer').defaultBinding)).toBe('Ctrl+Shift+1');
    expect(formatMenuAccelerator(b({ mod: true, alt: true, shift: true, key: 'ArrowLeft' }))).toBe('Cmd+Alt+Shift+ArrowLeft');
    expect(formatMenuAccelerator(b({ mod: true, key: 'k' }))).toBe('Cmd+K');
    expect(formatMenuAccelerator(b({ alt: true, key: ' ' }))).toBe('Alt+Space');
    expect(formatMenuAccelerator(b({ mod: true, key: '\\' }))).toBe('Cmd+\\');
    expect(formatMenuAccelerator(b({ key: 'F12' }))).toBe('F12');
  });

  it('sends nothing for a key the menu cannot draw', () => {
    expect(formatMenuAccelerator(b({ mod: true, key: '!' }))).toBeNull();
    expect(formatMenuAccelerator(b({ mod: true, key: 'F13' }))).toBeNull();
    expect(formatMenuAccelerator(b({ mod: true, key: 'Insert' }))).toBeNull();
  });
});

describe('formatBinding', () => {
  it('Mac shows ⌃⇧O for the new-thread chord (Cmd+Shift+letter is OS-reserved)', () => {
    expect(formatBinding(shortcutDef('newThread').defaultBinding, true)).toBe('⌃⇧O');
  });
  it('Mac shows ⌘K for search, the palette chord of Slack, Linear and Notion', () => {
    expect(formatBinding(shortcutDef('searchEverywhere').defaultBinding, true)).toBe('⌘K');
  });
  it('non-Mac shows Ctrl+Shift+O and Ctrl+K', () => {
    expect(formatBinding(shortcutDef('newThread').defaultBinding, false)).toBe('Ctrl+Shift+O');
    expect(formatBinding(shortcutDef('searchEverywhere').defaultBinding, false)).toBe('Ctrl+K');
  });
  it('shows the familiar defaults for the app-wide shortcuts', () => {
    expect(formatBinding(shortcutDef('openSettings').defaultBinding, true)).toBe('⌘,');
    expect(formatBinding(shortcutDef('showShortcuts').defaultBinding, true)).toBe('⌘/');
    expect(formatBinding(shortcutDef('searchFiles').defaultBinding, true)).toBe('⌘P');
    expect(formatBinding(shortcutDef('stopThread').defaultBinding, true)).toBe('⌘.');
    expect(formatBinding(shortcutDef('copyLastResponse').defaultBinding, true)).toBe('⌃⇧C');
    expect(formatBinding(shortcutDef('focusNewestToast').defaultBinding, true)).toBe('⌃⇧N');
    expect(formatBinding(shortcutDef('openNotifications').defaultBinding, true)).toBe('⌃⇧I');
  });
  it('asks a side question on Alt+Enter, beside the plain Enter that sends', () => {
    expect(formatBinding(shortcutDef('askSideQuestion').defaultBinding, true)).toBe('⌥↵');
    expect(formatBinding(shortcutDef('askSideQuestion').defaultBinding, false)).toBe('Alt+↵');
  });
  it('renders Escape as Esc, and a bare F-key as itself', () => {
    expect(formatBinding(shortcutDef('focusComposer').defaultBinding, true)).toBe('⇧Esc');
    expect(formatBinding(shortcutDef('focusComposer').defaultBinding, false)).toBe('Shift+Esc');
    expect(formatBinding(shortcutDef('renameThread').defaultBinding, false)).toBe('F2');
  });
  it('Mac shows ⌃⇧3 for a mod+shift+digit pane toggle (Cmd+Shift+digit hits the screenshot chords)', () => {
    expect(formatBinding(shortcutDef('toggleContentPane').defaultBinding, true)).toBe('⌃⇧3');
    expect(formatBinding(shortcutDef('toggleContentPane').defaultBinding, false)).toBe('Ctrl+Shift+3');
  });
  it('renders arrow keys as glyphs on both platforms', () => {
    expect(formatBinding(shortcutDef('widenThreadPane').defaultBinding, true)).toBe('⌘⌥→');
    expect(formatBinding(shortcutDef('narrowThreadPane').defaultBinding, false)).toBe('Ctrl+Alt+←');
    expect(formatBinding(shortcutDef('historyBack').defaultBinding, true)).toBe('⌘⌥↓');
    expect(formatBinding(shortcutDef('narrowThreadDrawer').defaultBinding, false)).toBe('Ctrl+Alt+Shift+←');
  });
  it('renders Enter as the ↵ glyph and keeps ⌘ (Enter is not an OS-reserved alnum chord)', () => {
    expect(formatBinding(shortcutDef('maximizePaneGroup').defaultBinding, true)).toBe('⌘⇧↵');
    expect(formatBinding(shortcutDef('maximizePaneGroup').defaultBinding, false)).toBe('Ctrl+Shift+↵');
  });
  it('renders the mod+arrow turn shortcuts as ⌘↑ / ⌘↓ (arrows are not OS-reserved alnum chords)', () => {
    expect(formatBinding(shortcutDef('prevTurnOrNotification').defaultBinding, true)).toBe('⌘↑');
    expect(formatBinding(shortcutDef('nextTurnOrNotification').defaultBinding, true)).toBe('⌘↓');
    expect(formatBinding(shortcutDef('nextTurnOrNotification').defaultBinding, false)).toBe('Ctrl+↓');
  });
});

describe('SHORTCUT_DEFS registry invariants', () => {
  it('no two shortcuts share a default binding', () => {
    const serialized = SHORTCUT_DEFS.map((d) => serializeBinding(d.defaultBinding));
    expect(new Set(serialized).size).toBe(SHORTCUT_DEFS.length);
  });
  it('every default binding is a bindable chord', () => {
    for (const def of SHORTCUT_DEFS) {
      expect(isBindableChord(def.defaultBinding), def.id).toBe(true);
    }
  });
  it('exposes turn-by-turn conversation shortcuts on the mod+arrow keys', () => {
    expect(shortcutDef('prevTurnOrNotification').defaultBinding).toEqual({ mod: true, shift: false, alt: false, key: 'ArrowUp' });
    expect(shortcutDef('nextTurnOrNotification').defaultBinding).toEqual({ mod: true, shift: false, alt: false, key: 'ArrowDown' });
    expect(shortcutDef('prevTurnOrNotification').category).toBe('Navigation');
    expect(shortcutDef('nextTurnOrNotification').category).toBe('Navigation');
  });
  it('exposes the customizable "Open thread actions" shortcut', () => {
    const def = shortcutDef('openThreadActions');
    expect(def.category).toBe('Navigation');
    expect(def.defaultBinding).toEqual({ mod: true, shift: true, alt: false, key: 'm' });
  });
});

describe('the toggle shortcuts', () => {
  it.each([
    ['followLiveEdge', '⌃⇧L'],
    ['toggleCall', '⌃⇧H'],
    ['openAgentMenu', '⌃⇧G'],
    ['showThreadDiff', '⌃⇧D'],
    ['applyChange', '⌃⇧A'],
    ['toggleAppFullscreen', '⌃⇧F'],
    ['toggleSourceView', '⌃⇧S'],
    ['toggleLineWrap', '⌃⇧B'],
    ['toggleThreadFilter', '⌃⇧U'],
    ['searchThreads', '⌃⇧K'],
    ['toggleMenuDrawer', '⌃⇧X'],
  ] as const)('%s defaults to %s on a Mac', (id, display) => {
    expect(formatBinding(shortcutDef(id).defaultBinding, true)).toBe(display);
  });

  it('refreshes the content pane on the browser reload chord', () => {
    expect(formatBinding(shortcutDef('refreshPanel').defaultBinding, true)).toBe('⌘R');
    expect(formatBinding(shortcutDef('refreshPanel').defaultBinding, false)).toBe('Ctrl+R');
  });

  it('uses no key that is a dead key on common non-US layouts', () => {
    const deadOnSomeLayout = new Set(['`', '´', '^', '~', '¨']);
    expect(SHORTCUT_DEFS.filter((d) => deadOnSomeLayout.has(d.defaultBinding.key)).map((d) => d.id)).toEqual([]);
  });

  it('opens the thread terminal on VS Code\'s panel chord', () => {
    expect(formatBinding(shortcutDef('toggleThreadTerminal').defaultBinding, true)).toBe('⌘J');
    expect(formatBinding(shortcutDef('toggleThreadTerminal').defaultBinding, false)).toBe('Ctrl+J');
  });

  it('marks Apply, the voice call and the terminal, and nothing else, host-only', () => {
    expect(SHORTCUT_DEFS.filter((d) => d.hostOnly).map((d) => d.id)).toEqual(['toggleCall', 'toggleThreadTerminal', 'applyChange']);
  });
});

describe('mnemonics', () => {
  it('name the letter the default chord actually uses', () => {
    for (const def of SHORTCUT_DEFS) {
      const letter = /^([A-Z0-9]) for /.exec(def.mnemonic ?? '')?.[1];
      if (letter) expect(def.defaultBinding.key, def.id).toBe(letter.toLowerCase());
    }
  });

  it('name no modifier glyph, since the page shows them on every platform', () => {
    for (const def of SHORTCUT_DEFS) expect(def.mnemonic ?? '', def.id).not.toMatch(/[⌘⌃⌥⇧]|Ctrl|Cmd/);
  });

  it('avoid text-editing chords and shifted digits that collide with ISO punctuation shortcuts', () => {
    const reserved = new Set(['mod+shift+v', 'mod+shift+z', 'mod+shift+0', 'mod+shift+7']);
    for (const def of SHORTCUT_DEFS) {
      expect(reserved.has(serializeBinding(def.defaultBinding)), def.id).toBe(false);
    }
  });
});

describe('isBindableChord', () => {
  it('accepts modifier chords', () => {
    expect(isBindableChord({ mod: true, shift: false, alt: false, key: 'k' })).toBe(true);
    expect(isBindableChord({ mod: false, shift: false, alt: true, key: 'k' })).toBe(true);
  });
  it('rejects a bare letter (would collide with type-to-focus)', () => {
    expect(isBindableChord({ mod: false, shift: true, alt: false, key: 'a' })).toBe(false);
  });
});

describe('bindingSearchText', () => {
  it('includes space- and plus-separated forms for both Ctrl and Cmd', () => {
    const text = bindingSearchText({ mod: true, shift: false, alt: false, key: 'k' });
    expect(text).toContain('ctrl k');
    expect(text).toContain('ctrl+k');
    expect(text).toContain('cmd k');
    expect(text).toContain('cmd+k');
  });
  it('includes shift in chord aliases', () => {
    const text = bindingSearchText({ mod: true, shift: true, alt: false, key: 'w' });
    expect(text).toContain('ctrl shift w');
    expect(text).toContain('ctrl+shift+w');
  });
});

describe('bindingsEqual', () => {
  it('compares all fields', () => {
    expect(bindingsEqual({ mod: true, shift: false, alt: false, key: 'k' }, { mod: true, shift: false, alt: false, key: 'k' })).toBe(true);
    expect(bindingsEqual({ mod: true, shift: false, alt: false, key: 'k' }, { mod: true, shift: true, alt: false, key: 'k' })).toBe(false);
  });
});
