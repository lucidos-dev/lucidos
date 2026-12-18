import { describe, it, expect, beforeEach, vi } from 'vitest';
import { classifyChord, dispatchForwardedChord } from '../../../hooks/useKeyboardShortcuts';

vi.mock('../../../utils/platform', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../utils/platform')>()),
  clipboardAbilities: () => ({ copy: true, paste: false }),
}));
vi.mock('../../../utils/clipboard', () => ({ copyToClipboard: vi.fn() }));
vi.mock('../../../utils/openExternalUrl', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../utils/openExternalUrl')>()),
  openExternalUrl: vi.fn(),
}));

vi.mock('../../../store/actions/apps', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../../store/actions/apps')>();
  return { ...actual, toggleAppFullscreen: vi.fn(), appPopoutHref: () => '/example/#app=habit-tracker' };
});

import { toggleSourceView, toggleLineWrap, toggleAppFullscreenIfShown } from '../ContentHeaderActions';
import { toggleAppFullscreen } from '../../../store/actions/apps';
import { copyToClipboard } from '../../../utils/clipboard';
import { openExternalUrl } from '../../../utils/openExternalUrl';
import {
  diffFitsSideBySide, diffSideBySide, diffWholeFile, encodeRepoPath, filePreviewEditing,
  filePreviewSource, filePreviewWrap, panelOverlay, repoDiff, workspacePath,
} from '../../../store/store';

beforeEach(() => {
  vi.clearAllMocks();
  filePreviewSource.value = false;
  filePreviewWrap.value = false;
  filePreviewEditing.value = false;
  panelOverlay.value = null;
  diffWholeFile.value = false;
  diffSideBySide.value = false;
  diffFitsSideBySide.value = false;
  repoDiff.value = { status: 'not-loaded' };
});

describe('the source shortcut', () => {
  it('flips a rendered document to its source', () => {
    panelOverlay.value = { type: 'file-preview', path: 'artifacts/notes.md' };
    toggleSourceView();
    expect(filePreviewSource.value).toBe(true);
  });

  it('does nothing for a file with no rendered view', () => {
    panelOverlay.value = { type: 'file-preview', path: 'artifacts/script.py' };
    toggleSourceView();
    expect(filePreviewSource.value).toBe(false);
  });

  it('does nothing while the file is being edited', () => {
    panelOverlay.value = { type: 'file-preview', path: 'artifacts/notes.md' };
    filePreviewEditing.value = true;
    toggleSourceView();
    expect(filePreviewSource.value).toBe(false);
  });

  it('does nothing when the pane shows no file', () => {
    panelOverlay.value = null;
    toggleSourceView();
    expect(filePreviewSource.value).toBe(false);
  });
});

describe('the wrap shortcut', () => {
  it('wraps the line-numbered source view', () => {
    panelOverlay.value = { type: 'file-preview', path: 'artifacts/script.py' };
    toggleLineWrap();
    expect(filePreviewWrap.value).toBe(true);
  });

  it('does nothing over a rendered document, which wraps by itself', () => {
    panelOverlay.value = { type: 'file-preview', path: 'artifacts/notes.md' };
    toggleLineWrap();
    expect(filePreviewWrap.value).toBe(false);
  });
});

describe('the fullscreen shortcut', () => {
  it('toggles fullscreen over an open app', () => {
    panelOverlay.value = { type: 'app-ui', app: { id: 'habit-tracker' } } as unknown as typeof panelOverlay.value;
    toggleAppFullscreenIfShown();
    expect(toggleAppFullscreen).toHaveBeenCalledTimes(1);
  });

  it('does nothing when the pane shows no app', () => {
    panelOverlay.value = { type: 'file-preview', path: 'artifacts/notes.md' };
    toggleAppFullscreenIfShown();
    expect(toggleAppFullscreen).not.toHaveBeenCalled();
  });
});

const ctrlShift = (key: string) => ({ key, ctrlKey: true, metaKey: false, shiftKey: true, altKey: false });
const press = (key: string) => dispatchForwardedChord(ctrlShift(key));

it('opens the same app landing link as the header control', () => {
  vi.stubGlobal('location', new URL('https://example.test/workspace/'));
  try {
    panelOverlay.value = { type: 'app-ui', app: { id: 'habit-tracker' } } as unknown as typeof panelOverlay.value;
    press('t');
    expect(openExternalUrl).toHaveBeenCalledWith('https://example.test/example/#app=habit-tracker', undefined);
  } finally {
    vi.unstubAllGlobals();
  }
});

it('copies the active file path and starts editing only when offered', () => {
  workspacePath.value = '/workspaces/example';
  panelOverlay.value = { type: 'file-preview', path: 'artifacts/diagram.png' };
  expect(classifyChord(ctrlShift('j'))).toBeNull();
  press('j');
  expect(filePreviewEditing.value).toBe(false);

  panelOverlay.value = { type: 'file-preview', path: 'artifacts/notes.md' };
  press('p');
  expect(copyToClipboard).toHaveBeenCalledWith('/workspaces/example/data/artifacts/notes.md', 'Path copied');
  press('j');
  expect(filePreviewEditing.value).toBe(true);
  expect(classifyChord(ctrlShift('j'))).toBeNull();
  expect(classifyChord(ctrlShift('p'))).toBeNull();
});

it('toggles the diff views, and leaves the split chord alone when it cannot fit', () => {
  panelOverlay.value = {
    type: 'file-preview',
    path: encodeRepoPath({ repoId: 'example', mode: 'diff', path: 'src/main.rs' }),
  };
  repoDiff.value = { status: 'loaded', data: { files: [{ path: 'src/main.rs', status: 'modified', hunks: [] }] } };
  expect(classifyChord(ctrlShift('8'))).toBeNull();
  press('8');
  expect(diffSideBySide.value).toBe(false);
  diffFitsSideBySide.value = true;
  press('8');
  expect(diffSideBySide.value).toBe(true);
  press('r');
  expect(diffWholeFile.value).toBe(true);
  expect(classifyChord(ctrlShift('8'))).toBeNull();
  press('r');
  expect(diffWholeFile.value).toBe(false);
});

it.each(['t', 'p', '8', 'r', 'j'])('does not claim Ctrl+Shift+%s when no preview is open', (key) => {
  expect(classifyChord(ctrlShift(key))).toBeNull();
});
