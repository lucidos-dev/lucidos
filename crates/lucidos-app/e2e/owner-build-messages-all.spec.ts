import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import { navigateToApp, patchBootstrap } from './helpers';

const COMMIT = 'a'.repeat(40);
const RELAUNCH = './scripts/web-dev.sh -w ~/workspaces/myws -b';

async function openWithFailure(page: Page, failure: Record<string, unknown>) {
  const status = {
    build_id: 'e2e', update_available: false, packaged: false, build_state: 'idle',
    source_behind_head: false, head_commit: COMMIT,
    build_failure: { summary: 'waits for the owner', repeatable: false, ...failure },
  };
  await page.route('**/api/v1/engine/version-status', (route) => route.fulfill({ json: status }));
  await patchBootstrap(page, () => ({ engine_version_status: { data: status } }));
  await navigateToApp(page);
  const toast = page.locator('.toast.toast-error');
  await expect(toast).toHaveCount(1);
  return toast;
}

async function shot(page: Page, name: string) {
  await page.screenshot({ path: test.info().outputPath(`${name}.png`) });
}

test('the relaunch message shows the whole command to copy', async ({ page }) => {
  const toast = await openWithFailure(page, { kind: 'relaunch-needed', remedy: RELAUNCH });
  await expect(toast).toContainText('Relaunch Lucidos to finish a security update');
  await expect(toast).toContainText(RELAUNCH);
  await expect(toast.getByRole('button', { name: 'Copy command' })).toBeVisible();
  await shot(page, 'relaunch');
});

test('the review message lists commits, and Trust and build confirms the newest', async ({ page }) => {
  const trusted: string[] = [];
  await page.route('**/api/v1/engine/rebuild*', (route) => {
    trusted.push(new URL(route.request().url()).search);
    return route.fulfill({ status: 202 });
  });
  const toast = await openWithFailure(page, {
    kind: 'awaits-review',
    review: {
      commit: COMMIT, total: 4,
      newest: ['fix: correct the drawer padding (Test User)', 'chore: bump the icon set (Test User)', 'docs: explain the drawer (Test User)'],
    },
  });
  await expect(toast).toContainText('main has 4 commits to review before a build');
  await expect(toast).toContainText('fix: correct the drawer padding (Test User)');
  await expect(toast).toContainText('and 1 more');
  await expect(toast.getByRole('button', { name: 'Show build log' })).toBeVisible();
  await shot(page, 'review');
  await toast.getByRole('button', { name: 'Trust and build' }).click();
  await expect.poll(() => trusted).toEqual([`?trust=${COMMIT}`]);
});

test('a main that went back past the running version shows the relaunch command', async ({ page }) => {
  const toast = await openWithFailure(page, {
    kind: 'awaits-review', remedy: RELAUNCH, review: { commit: COMMIT, total: 0, newest: [] },
  });
  await expect(toast).toContainText('main went back to an older commit');
  await expect(toast).toContainText(RELAUNCH);
  await expect(toast.getByRole('button', { name: 'Copy command' })).toBeVisible();
  await expect(toast.getByRole('button', { name: 'Trust and build' })).toHaveCount(0);
  await shot(page, 'went-back');
});

const access = {
  host: 'github.com', address: 'https://github.com/example-org/example-repo.git', repository: 'example-org/example-repo',
  finding: 'missing', references: true,
  token_page: { name: 'GitHub', url: 'https://github.com/settings/personal-access-tokens/new?contents=read', steps: ['Read access is filled in.', 'Pick example-repo.', 'Copy the token.'] },
};

test('setup keeps the pasted token on failure and joins a proven build without trusting', async ({ page }) => {
  let requests = 0;
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  await page.route('**/api/v1/engine/origin-access', async route => {
    requests++;
    expect(route.request().postDataJSON()).toEqual({ address: access.address, value: 'sample-token' });
    if (requests === 1) return route.fulfill({ status: 409, json: { error: 'GitHub refused this token.' } });
    await pending;
    await route.fulfill({ json: { trusted: true } });
  });
  const toast = await openWithFailure(page, { kind: 'awaits-review', review: { commit: COMMIT, total: 38, newest: [], access } });
  await expect(toast).toContainText('Lucidos cannot sign in to github.com');
  await expect(toast).toContainText('38 new commits');
  for (const name of ['Show build log', 'Trust and build']) await expect(toast.getByRole('button', { name })).toBeVisible();
  await toast.getByRole('button', { name: 'Set up access' }).click();
  await expect(page.getByRole('link', { name: 'Create a token on GitHub' })).toHaveAttribute('href', access.token_page.url);
  await expect(page.getByText('From 1Password')).toBeVisible();
  const token = page.getByPlaceholder('Paste the token');
  await token.fill('sample-token');
  const save = page.getByRole('button', { name: 'Save and check' });
  await save.click();
  await expect(page.getByText('GitHub refused this token.')).toBeVisible();
  await expect(token).toHaveValue('sample-token');
  await page.route('**/api/v1/engine/version-status', route => route.fulfill({ json: { build_state: 'building', packaged: false } }));
  await save.click();
  await expect(page.getByRole('button', { name: 'Checking…' })).toBeDisabled();
  release();
  await expect(page.locator('.toast-success')).toContainText('All 38 commits match main there.');
  await expect(token).toHaveCount(0);
  expect(requests).toBe(2);
});

test('reference mode refuses a literal and leaving a pending refusal restores setup', async ({ page }) => {
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  const values: string[] = [];
  await page.route('**/api/v1/engine/origin-access', async route => {
    values.push(route.request().postDataJSON().value);
    await pending;
    await route.fulfill({ status: 409, json: { error: 'GitHub refused this token.' } });
  });
  const toast = await openWithFailure(page, { kind: 'awaits-review', review: { commit: COMMIT, total: 1, newest: ['fix: adjust padding (Test User)'], access } });
  const setup = toast.getByRole('button', { name: 'Set up access' });
  await setup.click();
  await page.getByText('From 1Password').click();
  const reference = page.getByPlaceholder('op://vault/item/field');
  await reference.fill('sample-token');
  const save = page.getByRole('button', { name: 'Save and check' });
  await save.click();
  expect(await reference.evaluate(input => (input as HTMLInputElement).validity.patternMismatch)).toBe(true);
  await reference.fill('op://vault/repository/token');
  await save.click();
  await expect.poll(() => values).toEqual(['op://vault/repository/token']);
  await page.keyboard.press('Escape');
  await expect(reference).toHaveCount(0);
  release();
  await expect(setup).toBeVisible();
});

test('generic setup without references can be canceled and reopened', async ({ page }) => {
  const generic = { ...access, address: 'https://example.org/team/project', host: 'example.org', repository: 'team/project', references: false, token_page: null };
  const toast = await openWithFailure(page, { kind: 'awaits-review', review: { commit: COMMIT, total: 1, newest: [], access: generic } });
  const setup = toast.getByRole('button', { name: 'Set up access' });
  await setup.click();
  await expect(page.locator('.credential-instructions')).toContainText('example.org/team/project');
  await expect(page.getByText('From 1Password')).toHaveCount(0);
  await expect(page.locator('.credential-instructions')).toContainText('Basic Auth');
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(setup).toBeVisible();
});

test('the source mismatch message offers a retry and the log', async ({ page }) => {
  const toast = await openWithFailure(page, { kind: 'source-mismatch' });
  await expect(toast).toContainText('The source on disk does not match its commit');
  await expect(toast.getByRole('button', { name: 'Retry build' })).toBeVisible();
  await expect(toast.getByRole('button', { name: 'Show build log' })).toBeVisible();
  await shot(page, 'mismatch');
});
