// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { installWorkspaceStorage } from '../utils/workspaceStorage';
import { endRun, startRun } from './workspaceRun';
import { createWorkspaceState, startWorkspaceEffects, stopWorkspaceEffects } from './workspaceState';

it('seeds each workspace from its own storage without replacing mounted signals or carrying drafts', async () => {
  const frame = document.createElement('iframe');
  document.body.append(frame);
  vi.stubGlobal('localStorage', frame.contentWindow!.localStorage);
  const inStorage = (workspace: string) => installWorkspaceStorage(localStorage, workspace);
  const change = (workspace: string) => {
    stopWorkspaceEffects();
    endRun();
    inStorage(workspace);
    createWorkspaceState();
    startRun();
    startWorkspaceEffects();
  };
  try {
    inStorage('bravo');
    localStorage.setItem('lucidos-thread-channel-filter', '["trigger"]');
    localStorage.setItem('lucidos-selected-repo-ids', '["bravo-repo"]');
    localStorage.setItem('lucidos-steps-expanded-v2', 'false');
    inStorage('alpha');
    localStorage.setItem('lucidos-thread-channel-filter', '["chat"]');
    localStorage.setItem('lucidos-selected-repo-ids', '["alpha-repo"]');
    const store = await import('./store');
    await import('./effects');
    const { getDraft, patchDraft } = await import('./composeDrafts');
    const filter = store.threadChannelFilter;
    const snapshot = () => ({ channel: [...filter.value], repo: [...store.selectedRepoIds.value], expanded: store.stepsExpanded.value });
    const alpha = { channel: ['chat'], repo: ['alpha-repo'], expanded: true };
    expect(snapshot()).toEqual(alpha);
    patchDraft('shared-thread-id', { text: 'In alpha' });

    change('bravo');
    expect(store.threadChannelFilter).toBe(filter);
    expect(snapshot()).toEqual({ channel: ['trigger'], repo: ['bravo-repo'], expanded: false });
    expect(getDraft('shared-thread-id').text).toBe('');
    patchDraft('shared-thread-id', { text: 'In bravo' });
    store.setSelectedRepoIds(new Set(['bravo-updated']));

    change('alpha');
    expect(snapshot()).toEqual(alpha);
    expect(getDraft('shared-thread-id').text).toBe('');
    expect(localStorage.getItem('lucidos-selected-repo-ids')).toBe('["alpha-repo"]');
    expect(localStorage.getItem('lucidos-steps-expanded-v2')).toBeNull();
  } finally {
    stopWorkspaceEffects();
    vi.unstubAllGlobals();
    frame.remove();
  }
}, 30_000);
