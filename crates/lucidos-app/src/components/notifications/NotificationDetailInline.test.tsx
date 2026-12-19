// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Tap } from '@lucidos/sdk';
import { dispatchDeepLink } from '../../store/actions/in-app-notification-toast';
import { parseDeepLinkFromSwMessage, parseDeepLinkFromUrl } from '../../store/actions/notification-deeplink';
import { activeMenuItem, credentials, panelOverlay, preferences, settingsLinkedFragment, settingsScrollTarget, settingsSubview } from '../../store/store';
import type { Notification } from '../../store/types';
import { SettingsView } from '../settings/SettingsView';
import { NotificationDetailInline } from './NotificationDetailInline';

const fragment = 'models:command-judge';
const tap: Tap = { kind: 'navigate', to: { target: 'settings', settings_view: 'models', fragment } };
const notification: Notification = {
  id: 'n1', task_id: 'trigger-1', title: 'Report trigger failed',
  message: 'The command judge timed out.', created_at: '2026-01-01T00:00:00Z', read: true, tap,
};

let host: HTMLDivElement;
let scrolled: HTMLElement[];
const originalScrollIntoView = HTMLElement.prototype.scrollIntoView;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  scrolled = [];
  HTMLElement.prototype.scrollIntoView = vi.fn(function (this: HTMLElement) {
    scrolled.push(this);
  });
  activeMenuItem.value = 'notifications';
  settingsSubview.value = 'main';
  panelOverlay.value = { type: 'notification-detail', notification };
  preferences.value = { status: 'loaded', data: {} };
  credentials.value = { status: 'loaded', data: [] };
});

afterEach(() => {
  act(() => render(null, host));
  host.remove();
  HTMLElement.prototype.scrollIntoView = originalScrollIntoView;
  activeMenuItem.value = 'files';
  settingsSubview.value = 'main';
  settingsLinkedFragment.value = null;
  settingsScrollTarget.value = null;
  panelOverlay.value = null;
  preferences.value = { status: 'not-loaded' };
  credentials.value = { status: 'not-loaded' };
});

function TestPane() {
  return activeMenuItem.value === 'settings' ? <SettingsView /> : <NotificationDetailInline />;
}

async function expectCommandJudgeLanding() {
  await vi.waitFor(() => {
    expect(activeMenuItem.value).toBe('settings');
    expect(settingsSubview.value).toBe('models');
    const row = host.querySelector(`[data-search-anchor="${fragment}"]`);
    expect(row?.textContent).toContain('Command judge');
    expect(scrolled).toContain(row);
  });
}

function detailActions() {
  return [...host.querySelectorAll<HTMLButtonElement>('.notification-detail-actions button')];
}

describe('the command-judge failure notification', () => {
  it('offers Change judge model as the primary inbox action and scrolls to the judge row', async () => {
    act(() => render(<TestPane />, host));
    const actions = detailActions();
    expect(actions.map(button => button.textContent)).toEqual(['Discuss', 'Open trigger', 'Change judge model']);
    expect(actions.slice(0, -1).every(button => button.classList.contains('action-btn-secondary'))).toBe(true);
    const primary = actions[actions.length - 1];
    expect(primary.className).toBe('action-btn');
    act(() => primary.click());
    await expectCommandJudgeLanding();
  });

  it('keeps the usual actions for another settings link', () => {
    panelOverlay.value = {
      type: 'notification-detail',
      notification: { ...notification, tap: { kind: 'navigate', to: { target: 'settings', settings_view: 'models' } } },
    };
    act(() => render(<TestPane />, host));
    expect(detailActions().map(button => [button.textContent, button.className])).toEqual([
      ['Discuss', 'action-btn'], ['Open trigger', 'action-btn'], ['Open settings', 'action-btn'],
    ]);
  });

  it.each(['service worker message', 'PWA launch URL'])('scrolls to the judge row from a push %s', async (source) => {
    act(() => render(<TestPane />, host));
    const target = source === 'service worker message'
      ? parseDeepLinkFromSwMessage({ notification_id: notification.id, tap })!
      : parseDeepLinkFromUrl(new URL(`https://example.com/#notification=${notification.id}&tap=${encodeURIComponent(JSON.stringify(tap))}`));
    act(() => { expect(dispatchDeepLink(target, 'os-notification')).toBe(true); });
    await expectCommandJudgeLanding();
  });
});
