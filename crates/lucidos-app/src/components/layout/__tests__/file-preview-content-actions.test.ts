import { describe, it, expect, beforeEach, vi } from 'vitest';

const platform = vi.hoisted(() => ({ isTauri: false, isIOSPwa: false, clipboardCopy: true }));
vi.mock('../../../utils/platform', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../utils/platform')>()),
  isTauri: () => platform.isTauri,
  isIOSPwa: () => platform.isIOSPwa,
  clipboardAbilities: () => ({ copy: platform.clipboardCopy, paste: false }),
}));

const { filePreviewContentActions } = await import('../ContentHeaderActions');
const {
  repositories,
  workspacePath,
  panelOverlay,
  filePreviewSource,
  filePreviewEditing,
  filePreviewWrap,
  diffWholeFile,
  diffFitsSideBySide,
  repoDiff,
  repoPending,
} = await import('../../../store/store');

const keysOf = (path: string, mobile = false) => filePreviewContentActions(path, mobile).map((a) => a.key);

describe('filePreviewContentActions', () => {
  beforeEach(() => {
    (globalThis as unknown as { window: { location: unknown } }).window.location =
      { pathname: '/dev/', search: '', href: 'https://localhost:5251/dev/' };
    platform.isTauri = false;
    platform.isIOSPwa = false;
    platform.clipboardCopy = true;
    workspacePath.value = '/home/user/workspaces/dev';
    repositories.value = { status: 'loaded', data: [] };
    panelOverlay.value = null;
    filePreviewSource.value = false;
    filePreviewEditing.value = false;
    filePreviewWrap.value = false;
    diffWholeFile.value = false;
    diffFitsSideBySide.value = false;
    repoDiff.value = { status: 'not-loaded' };
    repoPending.value = null;
  });

  it('keeps the wrap toggle listed and pressed while wrapping is on', () => {
    const path = 'artifacts/notes.md';
    panelOverlay.value = { type: 'file-preview', path };
    filePreviewSource.value = true;
    filePreviewWrap.value = true;

    const wrap = filePreviewContentActions(path, false).find((a) => a.key === 'wrap-toggle');
    expect(wrap).toBeDefined();
    expect(wrap?.active).toBe(true);
  });

  it('returns nothing while the file is being edited', () => {
    filePreviewEditing.value = true;
    expect(filePreviewContentActions('artifacts/notes.md', false)).toEqual([]);
  });

  it('offers popout, copy-path, find, wrap, the source toggle and edit, in that order', () => {
    const path = 'artifacts/notes.md';
    panelOverlay.value = { type: 'file-preview', path };
    filePreviewSource.value = true;

    expect(keysOf(path)).toEqual(['open-in-tab', 'copy-path', 'find', 'wrap-toggle', 'source-toggle', 'edit']);
  });

  it('keeps the source toggle at the same offset from the right when toggled', () => {
    const path = 'artifacts/notes.md';
    panelOverlay.value = { type: 'file-preview', path };

    const renderedKeys = keysOf(path);
    const renderedOffsetFromRight = renderedKeys.length - 1 - renderedKeys.indexOf('source-toggle');

    filePreviewSource.value = true;
    const sourceKeys = keysOf(path);
    const sourceOffsetFromRight = sourceKeys.length - 1 - sourceKeys.indexOf('source-toggle');

    expect(sourceKeys.indexOf('wrap-toggle')).toBe(sourceKeys.indexOf('source-toggle') - 1);
    expect(sourceOffsetFromRight).toBe(renderedOffsetFromRight);
  });

  it('keeps diff-whole-file and source-toggle at the same offset from the right as dependent toggles appear and disappear', () => {
    const path = 'repo:repo-1:diff#cid-1:README.md';
    repositories.value = { status: 'loaded', data: [{ id: 'repo-1', name: 'r', path: '/code/r' }] };
    panelOverlay.value = { type: 'file-preview', path };
    repoDiff.value = {
      status: 'loaded',
      data: { files: [{ path: 'README.md', status: 'modified', hunks: [] }] },
    };
    diffFitsSideBySide.value = true;

    const offsetFromRight = (keys: string[], key: string) => keys.length - 1 - keys.indexOf(key);

    const renderedDiff = keysOf(path);
    expect(renderedDiff).not.toContain('diff-side-by-side');
    expect(renderedDiff).not.toContain('wrap-toggle');
    const wholeOffset = offsetFromRight(renderedDiff, 'diff-whole-file');
    const sourceOffset = offsetFromRight(renderedDiff, 'source-toggle');

    filePreviewSource.value = true;
    const hunksDiff = keysOf(path);
    expect(hunksDiff).toContain('diff-side-by-side');
    expect(hunksDiff).not.toContain('wrap-toggle');
    expect(offsetFromRight(hunksDiff, 'diff-whole-file')).toBe(wholeOffset);
    expect(offsetFromRight(hunksDiff, 'source-toggle')).toBe(sourceOffset);

    diffWholeFile.value = true;
    const wholeSource = keysOf(path);
    expect(wholeSource).not.toContain('diff-side-by-side');
    expect(wholeSource).toContain('wrap-toggle');
    expect(offsetFromRight(wholeSource, 'diff-whole-file')).toBe(wholeOffset);
    expect(offsetFromRight(wholeSource, 'source-toggle')).toBe(sourceOffset);

    filePreviewSource.value = false;
    const wholeRendered = keysOf(path);
    expect(wholeRendered).not.toContain('diff-side-by-side');
    expect(wholeRendered).not.toContain('wrap-toggle');
    expect(offsetFromRight(wholeRendered, 'diff-whole-file')).toBe(wholeOffset);
    expect(offsetFromRight(wholeRendered, 'source-toggle')).toBe(sourceOffset);
  });

  it('drops popout where the platform offers none, without breaking the rest', () => {
    platform.isIOSPwa = true;
    const path = 'artifacts/notes.md';
    panelOverlay.value = { type: 'file-preview', path };
    filePreviewSource.value = true;

    expect(keysOf(path)).toEqual(['copy-path', 'find', 'wrap-toggle', 'source-toggle', 'edit']);
  });

  it('drops copy-path where there is no clipboard, without breaking the rest', () => {
    platform.clipboardCopy = false;
    const path = 'artifacts/notes.md';
    panelOverlay.value = { type: 'file-preview', path };
    filePreviewSource.value = true;

    expect(keysOf(path)).toEqual(['open-in-tab', 'find', 'wrap-toggle', 'source-toggle', 'edit']);
  });

  it('offers neither the source toggle nor edit for a non-renderable, non-editable file', () => {
    expect(keysOf('artifacts/photo.png')).toEqual(['open-in-tab', 'copy-path']);
  });

  it('puts a pinned, disabled refresh first for a mobile diff, ahead of everything else', () => {
    const path = 'repo:repo-1:diff#cid-1:src/main.rs';
    repositories.value = { status: 'loaded', data: [{ id: 'repo-1', name: 'r', path: '/code/r' }] };
    panelOverlay.value = { type: 'file-preview', path };

    const mobileKeys = keysOf(path, true);
    expect(mobileKeys[0]).toBe('refresh');
    expect(mobileKeys).not.toContain('edit');
  });

  it('carries no mobile refresh on desktop, for the same diff', () => {
    const path = 'repo:repo-1:diff#cid-1:src/main.rs';
    repositories.value = { status: 'loaded', data: [{ id: 'repo-1', name: 'r', path: '/code/r' }] };
    panelOverlay.value = { type: 'file-preview', path };

    expect(keysOf(path, false)).not.toContain('refresh');
  });
});
