
export type ShortcutId =
  | 'newThread'
  | 'closeThread'
  | 'searchEverywhere'
  | 'searchFiles'
  | 'searchApps'
  | 'openSettings'
  | 'showShortcuts'
  | 'openNotifications'
  | 'focusComposer'
  | 'stopThread'
  | 'askSideQuestion'
  | 'copyLastResponse'
  | 'renameThread'
  | 'followLiveEdge'
  | 'toggleCall'
  | 'openAgentMenu'
  | 'showThreadDiff'
  | 'toggleThreadTerminal'
  | 'applyChange'
  | 'focusNewestToast'
  | 'openThreadActions'
  | 'toggleSubthreads'
  | 'toggleThreadFilter'
  | 'toggleDrawerGrouping'
  | 'openHomeThread'
  | 'openBrandMenu'
  | 'searchThreads'
  | 'toggleMenuDrawer'
  | 'historyBack'
  | 'historyForward'
  | 'prevThreadInList'
  | 'nextThreadInList'
  | 'prevTurnOrNotification'
  | 'nextTurnOrNotification'
  | 'toggleThreadDrawer'
  | 'toggleThreadPane'
  | 'toggleContentPane'
  | 'toggleDashboardRail'
  | 'maximizePaneGroup'
  | 'narrowThreadPane'
  | 'widenThreadPane'
  | 'narrowThreadDrawer'
  | 'widenThreadDrawer'
  | 'resetPaneLayout'
  | 'refreshPanel'
  | 'toggleAppFullscreen'
  | 'findInView'
  | 'toggleSourceView'
  | 'toggleLineWrap'
  | 'popOutContent'
  | 'copyFilePath'
  | 'toggleDiffSideBySide'
  | 'toggleDiffWholeFile'
  | 'editFilePreview'
  | 'zoomIn'
  | 'zoomOut'
  | 'zoomReset';

export type ShortcutCategory = 'Navigation' | 'Thread' | 'Panes' | 'View';

export interface Binding {
  mod: boolean;
  shift: boolean;
  alt: boolean;
  key: string;
}

export interface ShortcutDef {
  id: ShortcutId;
  label: string;
  category: ShortcutCategory;
  defaultBinding: Binding;
  mnemonic?: string;
  hostOnly?: boolean;
}

const B = (mod: boolean, shift: boolean, alt: boolean, key: string): Binding => ({ mod, shift, alt, key });

export const SHORTCUT_DEFS: readonly ShortcutDef[] = [
  { id: 'newThread', label: 'New thread', category: 'Navigation', defaultBinding: B(true, true, false, 'o'), mnemonic: 'ChatGPT\'s new chat chord' },
  { id: 'closeThread', label: 'Close thread (cascade)', category: 'Navigation', defaultBinding: B(true, true, false, 'w'), mnemonic: 'W, as in close window' },
  { id: 'searchEverywhere', label: 'Search everywhere', category: 'Navigation', defaultBinding: B(true, false, false, 'k'), mnemonic: 'The search chord in Slack, Linear and Notion' },
  { id: 'searchApps', label: 'Search apps or plugins (current list)', category: 'Navigation', defaultBinding: B(true, false, true, 'Enter'), mnemonic: 'Alt for Apps, Enter to open search' },
  { id: 'searchFiles', label: 'Search files', category: 'Navigation', defaultBinding: B(true, false, false, 'p'), mnemonic: 'Quick open in VS Code and Zed' },
  { id: 'openSettings', label: 'Open settings', category: 'Navigation', defaultBinding: B(true, false, false, ','), mnemonic: 'Settings in every Mac app' },
  { id: 'showShortcuts', label: 'Show keyboard shortcuts', category: 'Navigation', defaultBinding: B(true, false, false, '/'), mnemonic: 'The shortcut list in ChatGPT and Slack' },
  { id: 'openNotifications', label: 'Open notifications', category: 'Navigation', defaultBinding: B(true, true, false, 'i'), mnemonic: 'I for Incoming notifications' },
  { id: 'focusNewestToast', label: 'Focus newest toast', category: 'Navigation', defaultBinding: B(true, true, false, 'n'), mnemonic: 'N for Notice' },
  { id: 'openThreadActions', label: 'Open thread actions (highlighted drawer row, else open thread)', category: 'Navigation', defaultBinding: B(true, true, false, 'm'), mnemonic: 'M for Menu' },
  { id: 'toggleSubthreads', label: 'Expand or collapse sub-threads (focused thread)', category: 'Navigation', defaultBinding: B(true, true, false, 'e'), mnemonic: 'E for Expand' },
  { id: 'toggleThreadFilter', label: 'Show the thread filter or the thread list', category: 'Navigation', defaultBinding: B(true, true, false, 'u') },
  { id: 'toggleDrawerGrouping', label: 'Switch the thread list between Folders and Ongoing', category: 'Navigation', defaultBinding: B(true, true, false, 'y') },
  { id: 'openHomeThread', label: 'Open Home thread', category: 'Navigation', defaultBinding: B(true, true, false, '5') },
  { id: 'openBrandMenu', label: 'Open Lucidos menu', category: 'Navigation', defaultBinding: B(true, true, false, ' ') },
  { id: 'searchThreads', label: 'Search threads (thread drawer)', category: 'Navigation', defaultBinding: B(true, true, false, 'k'), mnemonic: 'Search everywhere\'s K, for threads only' },
  { id: 'toggleMenuDrawer', label: 'Open or close the menu drawer', category: 'Navigation', defaultBinding: B(true, true, false, 'x') },
  { id: 'historyBack', label: 'Back (focused pane)', category: 'Navigation', defaultBinding: B(true, false, true, 'ArrowDown') },
  { id: 'historyForward', label: 'Forward (focused pane)', category: 'Navigation', defaultBinding: B(true, false, true, 'ArrowUp') },
  { id: 'prevThreadInList', label: 'Previous thread in the open list or section (thread drawer)', category: 'Navigation', defaultBinding: B(false, false, true, 'ArrowUp'), mnemonic: 'Slack\'s previous channel chord' },
  { id: 'nextThreadInList', label: 'Next thread in the open list or section (thread drawer)', category: 'Navigation', defaultBinding: B(false, false, true, 'ArrowDown'), mnemonic: 'Slack\'s next channel chord' },
  { id: 'prevTurnOrNotification', label: 'Previous turn (thread) or newer notification', category: 'Navigation', defaultBinding: B(true, false, false, 'ArrowUp') },
  { id: 'nextTurnOrNotification', label: 'Next turn (thread) or older notification', category: 'Navigation', defaultBinding: B(true, false, false, 'ArrowDown') },
  { id: 'focusComposer', label: 'Focus the composer', category: 'Thread', defaultBinding: B(false, true, false, 'Escape'), mnemonic: 'Focus input in ChatGPT' },
  { id: 'stopThread', label: 'Stop the running thread', category: 'Thread', defaultBinding: B(true, false, false, '.'), mnemonic: 'The classic Mac Cancel' },
  { id: 'askSideQuestion', label: 'Side question mode (on or off)', category: 'Thread', defaultBinding: B(false, false, true, 'Enter'), mnemonic: 'Alt for an aside' },
  { id: 'copyLastResponse', label: 'Copy last response', category: 'Thread', defaultBinding: B(true, true, false, 'c'), mnemonic: 'C for Copy, as in ChatGPT' },
  { id: 'renameThread', label: 'Rename thread', category: 'Thread', defaultBinding: B(false, false, false, 'F2'), mnemonic: 'Rename in Windows Explorer and VS Code' },
  { id: 'followLiveEdge', label: 'Follow the live edge (arm or disarm)', category: 'Thread', defaultBinding: B(true, true, false, 'l'), mnemonic: 'L for Live' },
  { id: 'toggleCall', label: 'Start or end a voice call', category: 'Thread', defaultBinding: B(true, true, false, 'h'), mnemonic: 'Slack\'s huddle chord', hostOnly: true },
  { id: 'openAgentMenu', label: 'Open the model and effort list', category: 'Thread', defaultBinding: B(true, true, false, 'g'), mnemonic: 'G for aGent' },
  { id: 'showThreadDiff', label: 'Show what the thread changed', category: 'Thread', defaultBinding: B(true, true, false, 'd'), mnemonic: 'D for Diff' },
  { id: 'toggleThreadTerminal', label: 'Open or close the thread terminal', category: 'Thread', defaultBinding: B(true, false, false, 'j'), mnemonic: 'VS Code\'s panel chord', hostOnly: true },
  { id: 'applyChange', label: 'Apply the thread\'s change, or apply on settle', category: 'Thread', defaultBinding: B(true, true, false, 'a'), mnemonic: 'A for Apply', hostOnly: true },
  { id: 'toggleThreadDrawer', label: 'Focus or hide thread drawer', category: 'Panes', defaultBinding: B(true, true, false, '1'), mnemonic: 'Panes count 1, 2, 3 from the left' },
  { id: 'toggleThreadPane', label: 'Focus or hide thread pane', category: 'Panes', defaultBinding: B(true, true, false, '2'), mnemonic: 'Panes count 1, 2, 3 from the left' },
  { id: 'toggleContentPane', label: 'Focus or hide content pane', category: 'Panes', defaultBinding: B(true, true, false, '3'), mnemonic: 'Panes count 1, 2, 3 from the left' },
  { id: 'toggleDashboardRail', label: 'Show or hide the dashboard', category: 'Panes', defaultBinding: B(true, true, false, '4'), mnemonic: '4, the rightmost pane' },
  { id: 'maximizePaneGroup', label: 'Maximize focused side (Conversation or Canvas)', category: 'Panes', defaultBinding: B(true, true, false, 'Enter') },
  { id: 'narrowThreadPane', label: 'Narrow thread pane', category: 'Panes', defaultBinding: B(true, false, true, 'ArrowLeft') },
  { id: 'widenThreadPane', label: 'Widen thread pane', category: 'Panes', defaultBinding: B(true, false, true, 'ArrowRight') },
  { id: 'narrowThreadDrawer', label: 'Narrow thread drawer', category: 'Panes', defaultBinding: B(true, true, true, 'ArrowLeft') },
  { id: 'widenThreadDrawer', label: 'Widen thread drawer', category: 'Panes', defaultBinding: B(true, true, true, 'ArrowRight') },
  { id: 'resetPaneLayout', label: 'Reset pane layout', category: 'Panes', defaultBinding: B(true, false, true, '0'), mnemonic: '0, as in Reset zoom' },
  { id: 'refreshPanel', label: 'Refresh the content pane', category: 'View', defaultBinding: B(true, false, false, 'r'), mnemonic: 'Reload in every browser' },
  { id: 'toggleAppFullscreen', label: 'Fullscreen the open app', category: 'View', defaultBinding: B(true, true, false, 'f'), mnemonic: 'F for Fullscreen' },
  { id: 'findInView', label: 'Find in the focused pane (app, file or thread)', category: 'View', defaultBinding: B(true, false, false, 'f'), mnemonic: 'Find in every browser' },
  { id: 'toggleSourceView', label: 'Show source or rendered (file preview)', category: 'View', defaultBinding: B(true, true, false, 's'), mnemonic: 'S for Source' },
  { id: 'toggleLineWrap', label: 'Wrap long lines (source view)', category: 'View', defaultBinding: B(true, true, false, 'b'), mnemonic: 'B for line Break' },
  { id: 'popOutContent', label: 'Open the preview outside Lucidos', category: 'View', defaultBinding: B(true, true, false, 't'), mnemonic: 'T for Tab' },
  { id: 'copyFilePath', label: 'Copy the previewed file path', category: 'View', defaultBinding: B(true, true, false, 'p'), mnemonic: 'P for Path' },
  { id: 'toggleDiffSideBySide', label: 'Show side-by-side or unified diff', category: 'View', defaultBinding: B(true, true, false, '8') },
  { id: 'toggleDiffWholeFile', label: 'Show full file or diff only', category: 'View', defaultBinding: B(true, true, false, 'r') },
  { id: 'editFilePreview', label: 'Edit the previewed file', category: 'View', defaultBinding: B(true, true, false, 'j') },
  { id: 'zoomIn', label: 'Zoom in', category: 'View', defaultBinding: B(true, false, false, '='), mnemonic: 'Browser zoom' },
  { id: 'zoomOut', label: 'Zoom out', category: 'View', defaultBinding: B(true, false, false, '-'), mnemonic: 'Browser zoom' },
  { id: 'zoomReset', label: 'Reset zoom', category: 'View', defaultBinding: B(true, false, false, '0'), mnemonic: 'Browser zoom' },
] as const;

export function shortcutDef(id: ShortcutId): ShortcutDef {
  const def = SHORTCUT_DEFS.find((d) => d.id === id);
  if (!def) throw new Error(`Unknown shortcut id: ${id}`);
  return def;
}

export function shortcutSearchAnchor(id: ShortcutId): string {
  return `shortcut:${id}`;
}

export function normalizeKey(key: string): string {
  if (key === '+') return '=';
  return key.length === 1 ? key.toLowerCase() : key;
}

export type ChordEvent = Pick<KeyboardEvent, 'metaKey' | 'ctrlKey' | 'shiftKey' | 'altKey' | 'key'>
  & Partial<Pick<KeyboardEvent, 'code'>>;

function isPunctuationKey(key: string): boolean {
  return key.length === 1 && !/[\p{L}\p{N}\s]/u.test(key);
}

function digitOfCode(code: string | undefined): string | undefined {
  return code === undefined ? undefined : /^Digit([0-9])$/.exec(code)?.[1];
}

export function eventToBinding(e: ChordEvent): Binding {
  const key = normalizeKey(e.key);
  return {
    mod: e.metaKey || e.ctrlKey,
    shift: e.shiftKey && !isPunctuationKey(key),
    alt: e.altKey,
    key,
  };
}

export function matchesEvent(e: ChordEvent, b: Binding): boolean {
  if ((e.metaKey || e.ctrlKey) !== b.mod || e.altKey !== b.alt) return false;
  const shiftFits = e.shiftKey === b.shift;
  if (normalizeKey(e.key) === b.key) return shiftFits || (!b.shift && isPunctuationKey(b.key));
  return shiftFits && digitOfCode(e.code) === b.key;
}

export function bindingsEqual(a: Binding, b: Binding): boolean {
  return a.mod === b.mod && a.shift === b.shift && a.alt === b.alt && a.key === b.key;
}

export function isBindableChord(b: Binding): boolean {
  if (b.mod || b.alt) return true;
  return b.key.length > 1;
}

export function isComposerEnterChord(b: Binding): boolean {
  return b.key === 'Enter' && !b.alt && !(b.mod && b.shift);
}

export function serializeBinding(b: Binding): string {
  const parts: string[] = [];
  if (b.mod) parts.push('mod');
  if (b.shift) parts.push('shift');
  if (b.alt) parts.push('alt');
  parts.push(b.key);
  return parts.join('+');
}

export function parseBinding(s: string): Binding | null {
  const parts = s.split('+');
  const key = parts.pop();
  if (!key) return null;
  const set = new Set(parts);
  const normalized = normalizeKey(key);
  return {
    mod: set.has('mod'),
    shift: set.has('shift') && !isPunctuationKey(normalized),
    alt: set.has('alt'),
    key: normalized,
  };
}

export function bindingSearchText(b: Binding): string {
  const primaries = b.mod ? ['ctrl', 'cmd'] : [''];
  const mid: string[] = [];
  if (b.shift) mid.push('shift');
  if (b.alt) mid.push('alt');
  const out: string[] = [];
  for (const p of primaries) {
    const seq = [p, ...mid, b.key].filter(Boolean);
    out.push(seq.join(' '));
    out.push(seq.join('+'));
  }
  return out.join(' ').toLowerCase();
}

const KEY_GLYPHS: Record<string, string> = {
  ArrowLeft: '←',
  ArrowRight: '→',
  ArrowUp: '↑',
  ArrowDown: '↓',
  Enter: '↵',
  Escape: 'Esc',
  ' ': 'Space',
};

function macModIsCtrl(b: Binding): boolean {
  return b.mod && b.shift && /^[a-z0-9]$/.test(b.key);
}

export function formatBinding(b: Binding, isMac: boolean): string {
  const keyDisplay = KEY_GLYPHS[b.key] ?? (b.key.length === 1 ? b.key.toUpperCase() : b.key);
  if (isMac) {
    let out = '';
    if (b.mod) out += macModIsCtrl(b) ? '⌃' : '⌘';
    if (b.alt) out += '⌥';
    if (b.shift) out += '⇧';
    return out + keyDisplay;
  }
  const parts: string[] = [];
  if (b.mod) parts.push('Ctrl');
  if (b.alt) parts.push('Alt');
  if (b.shift) parts.push('Shift');
  parts.push(keyDisplay);
  return parts.join('+');
}

const MENU_NAMED_KEYS = new Set([
  'Enter', 'Tab', 'Backspace', 'Delete', 'Home', 'End', 'PageUp', 'PageDown', 'Escape',
  'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight',
  ...Array.from({ length: 12 }, (_, i) => `F${i + 1}`),
]);

function menuKey(key: string): string | null {
  if (key === ' ') return 'Space';
  if (/^[a-z0-9]$/.test(key)) return key.toUpperCase();
  if (/^[`\\[\],=\-.';/]$/.test(key)) return key;
  return MENU_NAMED_KEYS.has(key) ? key : null;
}

export function formatMenuAccelerator(b: Binding): string | null {
  const key = menuKey(b.key);
  if (key === null) return null;
  const parts: string[] = [];
  if (b.mod) parts.push(macModIsCtrl(b) ? 'Ctrl' : 'Cmd');
  if (b.alt) parts.push('Alt');
  if (b.shift) parts.push('Shift');
  parts.push(key);
  return parts.join('+');
}
