// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { DesktopThreadTitleBar } from '../ThreadView';
import { preferences, threadMap } from '../../../store/store';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';

const THREAD = 'thread-1';
let host: HTMLDivElement;

async function mount(meta: Parameters<typeof makeThreadState>[1] extends infer O ? O extends { meta?: infer M } ? M : never : never, terminalEnabled: boolean) {
  preferences.value = { status: 'loaded', data: { terminal_enabled: terminalEnabled ? 'true' : 'false' } };
  threadMap.value = new Map([[THREAD, makeThreadState(THREAD, { meta: { title: 'Demo thread', ...meta } })]]);
  await act(() => { render(<DesktopThreadTitleBar threadId={THREAD} />, host); });
}

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  threadMap.value = new Map();
  preferences.value = { status: 'not-loaded' };
});

describe('DesktopThreadTitleBar actions group', () => {
  it('groups pin and terminal buttons inside a single .thread-view-header-actions container', async () => {
    await mount({ state: 'active' }, true);

    const groups = host.querySelectorAll('.thread-view-header .thread-view-header-actions');
    expect(groups).toHaveLength(1);
    expect(groups[0].querySelector('.pin-btn')).not.toBeNull();
    expect(groups[0].querySelector('.thread-terminal-button')).not.toBeNull();
  });

  it('omits .thread-view-header-actions when neither pin nor terminal is shown', async () => {
    await mount({ state: 'composing' }, false);

    expect(host.querySelectorAll('.thread-view-header .thread-view-header-actions')).toHaveLength(0);
  });

  it('renders a single group when only pin is shown', async () => {
    await mount({ state: 'active' }, false);

    const groups = host.querySelectorAll('.thread-view-header .thread-view-header-actions');
    expect(groups).toHaveLength(1);
    expect(groups[0].querySelector('.pin-btn')).not.toBeNull();
    expect(groups[0].querySelector('.thread-terminal-button')).toBeNull();
  });

  it('renders a single group when only terminal is shown', async () => {
    await mount({ state: 'active', home: true }, true);

    const groups = host.querySelectorAll('.thread-view-header .thread-view-header-actions');
    expect(groups).toHaveLength(1);
    expect(groups[0].querySelector('.pin-btn')).toBeNull();
    expect(groups[0].querySelector('.thread-terminal-button')).not.toBeNull();
  });
});
