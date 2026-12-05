// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

import { ConfirmDialog } from '../ConfirmDialog';
import { confirmState, showConfirm } from '../../../store/store';
import { _resetOverlayStackForTesting } from '../../../store/overlayStack';

function settled(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe('the confirm dialog paints its OK by the caller\'s variant', () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    _resetOverlayStackForTesting();
    confirmState.value = { visible: false, message: '', okLabel: '' };
    host = document.createElement('div');
    document.body.appendChild(host);
    render(<ConfirmDialog />, host);
  });

  afterEach(() => {
    confirmState.peek().resolve?.(false);
    render(null, host);
    host.remove();
  });

  function okButton(): HTMLButtonElement {
    const ok = document.querySelector<HTMLButtonElement>('[data-role="confirm-ok"]');
    expect(ok, 'the dialog renders an OK button').not.toBeNull();
    return ok!;
  }

  it('is red for a destructive action', async () => {
    void showConfirm('Delete the trigger "Daily digest"?', 'Delete', { variant: 'danger' });
    await settled();
    expect(okButton().classList.contains('action-btn-danger')).toBe(true);
  });

  it('is the plain blue action button for everything else', async () => {
    void showConfirm('Archive this thread?', 'Archive', { variant: 'default' });
    await settled();
    const ok = okButton();
    expect(ok.classList.contains('action-btn')).toBe(true);
    expect(ok.classList.contains('action-btn-danger')).toBe(false);
  });

  it('moves focus to OK when a new confirm replaces the visible one', async () => {
    let first!: Promise<boolean>;
    await act(async () => {
      first = showConfirm('Archive this thread?', 'Archive', { variant: 'default' });
      await settled();
    });
    expect(document.activeElement).toBe(okButton());
    const cancel = host.querySelector<HTMLButtonElement>('[data-role="confirm-cancel"]')!;
    cancel.focus();
    expect(document.activeElement).toBe(cancel);

    await act(async () => {
      void showConfirm('Delete this trigger?', 'Delete', { variant: 'danger' });
      await settled();
    });
    expect(await first).toBe(false);
    expect(okButton().textContent).toBe('Delete');
    expect(document.activeElement).toBe(okButton());
  });

  it('keeps the scrollable details out of the Tab order', async () => {
    void showConfirm('Archive these threads?', 'Archive', {
      variant: 'default', details: { groups: [{ header: 'Current', items: ['Example thread'] }] },
    });
    await settled();
    expect(host.querySelector('.confirm-details')?.getAttribute('tabindex')).toBe('-1');
  });

  it('builds on the shared surface, with Cancel as the outlined secondary', async () => {
    void showConfirm('Revert this change?', 'Revert', { variant: 'default', title: 'Revert change' });
    await settled();
    const panel = document.querySelector('.confirm-dialog')!;
    expect(panel.classList.contains('surface')).toBe(true);
    expect(panel.querySelector('.surface-head .surface-title')?.textContent).toBe('Revert change');
    const cancel = panel.querySelector('[data-role="confirm-cancel"]')!;
    expect(cancel.classList.contains('action-btn-secondary')).toBe(true);
  });
});
