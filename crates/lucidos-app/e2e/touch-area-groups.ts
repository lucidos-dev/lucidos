import type { Page } from '@playwright/test';

const button = (label: string, classes = 'action-btn') => `<button class="${classes}">${label}</button>`;
const icon = (label: string, classes = 'icon-btn') =>
  `<button class="${classes}" aria-label="${label}"><svg viewBox="0 0 24 24" width="16" height="16"></svg></button>`;
const group = (classes: string, ...children: string[]) => `<div class="${classes}">${children.join('')}</div>`;

const WRAPPING = [
  group('permission-actions', button('Deny'), button('Allow once')),
  group('judge-fail-notice-actions', button('Change the judge'), button('Switch the judge')),
  group('surface-foot', button('Do more'), button('Cancel'), button('Discard it')),
  group('system-actions', button('Restart engine'), button('Rebuild engine')),
  group('list-row-actions managed-binary-actions', button('Check for one'), button('Install it')),
  group('welcome-provider-setup', button('Connect'), button('Use a key')),
  group(
    'repo-add-card',
    group('repo-add-path-row', button('Browse', 'action-btn repo-add-browse')),
    group('repo-add-actions', button('Cancel'), button('Add')),
  ),
  '<div class="split-button-menu" style="position: static">'
    + `${button('Discard')}${button('Hold…')}${button('Apply')}</div>`,
];

const ICONS = [
  group('model-route-moves', icon('Earlier'), icon('Later'), icon('Remove')),
  group('coding-agent-update-row-actions', icon('Skip'), icon('Install')),
  group('find-bar', icon('Previous match'), icon('Next match'), icon('Close find')),
  group(
    'response-header',
    button('Lucidos Agent', 'response-executor'),
    group('turn-controls', icon('Details'), icon('Steps'), icon('Collapse')),
    button('12:04', 'initiator-timestamp-button'),
  ),
  group(
    'prompt-actions-row',
    group(
      'prompt-actions-right',
      group('prompt-actions-cluster', icon('Diff', 'icon-btn header-icon'), icon('Apply on settle', 'icon-btn header-icon')),
    ),
  ),
];

export const TOUCH_GROUPS_ROOT = '#touch-groups';

export async function showTouchGroups(page: Page): Promise<void> {
  await page.evaluate(({ wrapping, icons, id }) => {
    const root = document.createElement('div');
    root.id = id;
    root.style.cssText = 'position:fixed;inset:0;z-index:9999;overflow:auto;padding:3rem 4rem;background:var(--bg-primary)';
    const slot = (html: string, width: string) => `<div style="width:${width};margin-bottom:4rem">${html}</div>`;
    root.innerHTML = wrapping.map((html) => slot(html, '9rem')).join('') + icons.map((html) => slot(html, '100%')).join('');
    document.body.append(root);
  }, { wrapping: WRAPPING, icons: ICONS, id: TOUCH_GROUPS_ROOT.slice(1) });
}
