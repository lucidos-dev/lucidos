// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import {
  repoSource,
  repoFiles,
  repoDiff,
  repoViewMode,
  repoPending,
  repoSelectedChangeId,
  type DiffFile,
} from '../../../store/store';
import { RepoFilesView, ChangesFileList } from '../RepoFilesView';

function diffFile(path: string, additions: number, deletions: number): DiffFile {
  const lines = [
    ...Array.from({ length: additions }, (_, i) => ({ type: 'addition' as const, content: `+${i}` })),
    ...Array.from({ length: deletions }, (_, i) => ({ type: 'deletion' as const, content: `-${i}` })),
  ];
  return {
    path,
    status: 'modified',
    hunks: [{ old_start: 1, old_count: deletions, new_start: 1, new_count: additions, lines }],
  };
}

describe('RepoFilesView segmented toggle and inline diff totals', () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    host = document.createElement('div');
    document.body.appendChild(host);
    repoSource.value = 'repo-1';
    repoPending.value = null;
    repoSelectedChangeId.value = 'change-1';
    repoViewMode.value = 'changes';
    repoFiles.value = { status: 'loaded', data: [] };
    repoDiff.value = {
      status: 'loaded',
      data: { files: [diffFile('src/a.ts', 5, 2), diffFile('src/b.ts', 3, 1)] },
    };
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    repoSource.value = null;
    repoPending.value = null;
    repoSelectedChangeId.value = null;
    repoViewMode.value = 'all';
    repoFiles.value = { status: 'not-loaded' };
    repoDiff.value = { status: 'not-loaded' };
  });

  it('uses the standard .segmented-control with inline diff stats and no duplicate total row', () => {
    act(() => render(<RepoFilesView />, host));

    const control = host.querySelector('.files-toolbar > .segmented-control[role="group"]');
    expect(control).not.toBeNull();
    const buttons = [...control!.querySelectorAll<HTMLButtonElement>('button.segmented-btn')];
    expect(buttons.map(b => b.textContent?.trim())).toEqual(['All Files', 'Changes (2)']);
    expect(buttons[0].getAttribute('aria-pressed')).toBe('false');
    expect(buttons[1].getAttribute('aria-pressed')).toBe('true');
    expect(buttons[1].classList.contains('active')).toBe(true);

    const toolbarStats = host.querySelector('.files-toolbar > .diff-stats');
    expect(toolbarStats?.textContent).toContain('+8');
    expect(toolbarStats?.textContent).toContain('-3');
    expect(host.querySelector('.diff-stats-total')).toBeNull();

    act(() => buttons[0].click());
    expect(repoViewMode.value).toBe('all');
    expect(buttons[0].getAttribute('aria-pressed')).toBe('true');
    expect(buttons[0].classList.contains('active')).toBe(true);
    expect(host.querySelector('.files-toolbar > .diff-stats')).toBeNull();
  });

  it('keeps .diff-stats-total when ChangesFileList is rendered standalone', () => {
    act(() => render(<ChangesFileList files={[diffFile('src/a.ts', 4, 1)]} />, host));
    expect(host.querySelector('.diff-stats-total')?.textContent).toContain('+4');
  });
});
