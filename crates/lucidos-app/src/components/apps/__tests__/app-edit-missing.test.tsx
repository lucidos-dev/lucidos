// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { AppUiEditModal } from '../AppUiEditModal';
import { closeAppForm } from '../../../store/actions/apps';
import { panelOverlay, appsList } from '../../../store/store';

vi.mock('../../../store/actions/apps', () => ({ closeAppForm: vi.fn() }));

const host = document.createElement('div');

afterEach(() => {
  render(null, host);
  panelOverlay.value = null;
  appsList.value = { status: 'not-loaded' };
});

it('closes again when the same inline slot switches to a different missing app', async () => {
  appsList.value = { status: 'loaded', data: [] };
  panelOverlay.value = { type: 'form', form: { type: 'app-edit', appId: 'missing-a' } };
  await act(() => { render(<AppUiEditModal />, host); });
  expect(closeAppForm).toHaveBeenCalledTimes(1);

  await act(() => {
    panelOverlay.value = { type: 'form', form: { type: 'app-edit', appId: 'missing-b' } };
  });
  expect(closeAppForm).toHaveBeenCalledTimes(2);
});
