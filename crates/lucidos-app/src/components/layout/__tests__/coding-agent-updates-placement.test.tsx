// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { CodingAgentUpdateStatus } from '../../../api/client/settings';
import { codingAgentUpdates } from '../../../store/codingAgentUpdates';
import { MobileAppHeader } from '../MobileAppHeader';

function makePendingUpdate(): CodingAgentUpdateStatus {
  return {
    agent: 'claude-code',
    state: 'installed',
    source: 'managed',
    path: '/opt/claude',
    installed_version: '2.1.332',
    latest_version: '2.1.336',
    archive_size_bytes: 410_000_000,
    source_host: 'storage.googleapis.com',
    update_pending: true,
    skipped: false,
    provider_missing: false,
    last_error: null,
    check_error: null,
  };
}

let host: HTMLDivElement;

beforeEach(() => {
  codingAgentUpdates.value = { status: 'not-loaded' };
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  codingAgentUpdates.value = { status: 'not-loaded' };
});

describe('CodingAgentUpdatesButton mobile placement', () => {
  it('renders only in the thread pane header, not in the threads list or content pane headers', async () => {
    codingAgentUpdates.value = { status: 'loaded', data: [makePendingUpdate()] };

    await act(() => {
      render(<MobileAppHeader />, host);
    });

    expect(host.querySelector('.mobile-thread-header .coding-agent-updates-trigger')).not.toBeNull();
    expect(host.querySelector('.mobile-threads-header .coding-agent-updates-trigger')).toBeNull();
    expect(host.querySelector('.mobile-content-header .coding-agent-updates-trigger')).toBeNull();
  });
});
