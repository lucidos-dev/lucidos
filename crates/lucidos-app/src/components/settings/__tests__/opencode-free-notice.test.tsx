// @vitest-environment jsdom
import { afterEach, beforeEach, describe, it, expect } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { OpenCodeFreeSettings } from '../OpenCodeFreeSettings';
import { preferences } from '../../../store/store';

describe('OpenCodeFreeSettings', () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    preferences.value = { status: 'loaded', data: {} };
    host = document.createElement('div');
    act(() => { render(<OpenCodeFreeSettings />, host); });
  });

  afterEach(() => {
    render(null, host);
    preferences.value = { status: 'not-loaded' };
  });

  it('renders the privacy notice beside the toggle, not behind the explainer', () => {
    const toggle = host.querySelector('input[type="checkbox"]');
    const notice = toggle?.closest('.settings-row')?.nextElementSibling;
    expect(notice?.classList.contains('settings-row-note')).toBe(true);
    expect(notice?.textContent).toMatch(/third-party relay/);
    expect(notice?.textContent).toMatch(/may train on what you send/);
  });

  it('offers no key field, because the tier is keyless', () => {
    expect(host.querySelectorAll('input')).toHaveLength(1);
    expect(host.querySelector('input[type="checkbox"]')).not.toBeNull();
  });

  it('follows changes to the served preference without remounting', () => {
    const toggle = host.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(toggle.checked).toBe(false);
    act(() => { preferences.value = { status: 'loaded', data: { opencode_free_enabled: 'true' } }; });
    expect(toggle.checked).toBe(true);
    act(() => { preferences.value = { status: 'loaded', data: { opencode_free_enabled: 'false' } }; });
    expect(toggle.checked).toBe(false);
  });
});
