// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import type { App } from '../../../store/types';
import { handleMarkdownLinkClick } from '../markdownLinkClick';

const route = vi.hoisted(() => ({
  appById: vi.fn(), app: vi.fn(), repo: vi.fn(), nav: vi.fn(), preview: vi.fn(), local: vi.fn(), toast: vi.fn(),
}));
vi.mock('../../../store/store', () => ({
  openImagePopupFromGroup: vi.fn(), showToast: route.toast, workspacePath: { value: '/workspace' },
}));
vi.mock('../../../store/actions/apps', () => ({ openApp: route.app, openAppById: route.appById }));
vi.mock('../../../store/actions/artifacts', () => ({ openLocalFileOnConfirm: route.local }));
vi.mock('../../../store/actions/filePreviewModal', () => ({ openFilePreviewModal: route.preview }));
vi.mock('../../../store/actions/triggers', () => ({ navigateToTrigger: vi.fn() }));
vi.mock('../../../store/actions/navigation-request', () => ({ handleNavigationRequest: route.nav }));
vi.mock('../../../store/actions/repoFileLink', () => ({ openRepoFileLink: route.repo }));

afterEach(() => vi.clearAllMocks());

function click(href: string, apps: App[] = [], setup?: (anchor: HTMLAnchorElement) => void) {
  const anchor = document.createElement('a');
  anchor.setAttribute('href', href);
  setup?.(anchor);
  anchor.addEventListener('click', event => handleMarkdownLinkClick(event, apps));
  const event = new MouseEvent('click', { bubbles: true, cancelable: true });
  anchor.dispatchEvent(event);
  expect(event.defaultPrevented).toBe(true);
}

it('delegates an app link missing from the cache, preserving its optional fragment', () => {
  click('#', [], anchor => {
    anchor.className = 'app-link';
    anchor.dataset.appId = 'new-app';
    anchor.dataset.appFragment = 'summary';
  });
  expect(route.appById).toHaveBeenLastCalledWith('new-app', undefined, 'summary');
  click('app:new-app');
  expect(route.appById).toHaveBeenLastCalledWith('new-app', undefined, undefined);
  expect(route.toast).not.toHaveBeenCalled();
});

it('delegates a repo link to the resolver rather than the OS or dead-link guard', () => {
  click('repo:example:file:README.md');
  expect(route.repo).toHaveBeenCalledWith(
    { locator: { mode: 'file', repoId: 'example', path: 'README.md' } }, undefined, route.preview,
  );
  expect(route.local).not.toHaveBeenCalled();
  expect(route.toast).not.toHaveBeenCalled();
});

it('gives a reserved panel name precedence over an app of the same name', () => {
  click('notifications', [{ id: 'notifications', name: 'Notifications' } as App]);
  expect(route.nav).toHaveBeenCalledWith({ target: 'notifications' });
  expect(route.app).not.toHaveBeenCalled();
});

it.each(['/artifacts/new.md', '/workspace/data/artifacts/new.md'])(
  'previews an uncached workspace artifact at %s instead of asking the OS to open it', href => {
    click(href);
    expect(route.preview).toHaveBeenCalledWith({ file_path: 'artifacts/new.md' });
    expect(route.local).not.toHaveBeenCalled();
  },
);

it('leaves absolute app and panel routes in the workspace but hands local files to the confirm flow', () => {
  click('/apps/new-app/index.html');
  expect(route.appById).toHaveBeenCalledWith('new-app', undefined, undefined);
  click('/notifications');
  expect(route.nav).toHaveBeenCalledWith({ target: 'notifications' });
  expect(route.local).not.toHaveBeenCalled();
  click('file:///downloads/example.pdf');
  expect(route.local).toHaveBeenCalledOnce();
  expect(route.preview).not.toHaveBeenCalled();
});
