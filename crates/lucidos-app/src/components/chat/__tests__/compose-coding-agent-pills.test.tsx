// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

let mockPiUsable = true;
const mockRecheckPi = vi.fn();
const mockSelectAgent = vi.fn();

vi.mock('../usePiUsable', () => ({
  usePiUsable: () => ({ usable: mockPiUsable, recheck: mockRecheckPi }),
}));

vi.mock('../../../store/actions/compose', async () => {
  const actual = await vi.importActual<typeof import('../../../store/actions/compose')>('../../../store/actions/compose');
  return {
    ...actual,
    selectComposeCodingAgent: (...args: unknown[]) => mockSelectAgent(...args),
  };
});

import { ComposeDestinationRow } from '../ComposeDestinationRow';
import { repositories, appsList } from '../../../store/store';
import { patchComposeSelection, clearComposeSelection } from '../../../store/composeSelections';

const THREAD = 'compose-pills-thread';
let host: HTMLDivElement;

beforeEach(() => {
  mockPiUsable = true;
  mockRecheckPi.mockReset();
  mockSelectAgent.mockReset();
  repositories.value = { status: 'loaded', data: [] };
  appsList.value = { status: 'loaded', data: [] };
  clearComposeSelection(THREAD);
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  clearComposeSelection(THREAD);
});

describe('ComposeDestinationRow coding-agent pills', () => {
  it('renders shared CodingAgentPill buttons in the destination row after the picker when a coding target is selected', async () => {
    patchComposeSelection(THREAD, { codingAgent: 'pi' });

    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
    });

    const destRow = host.querySelector('.compose-destination-row');
    const picker = destRow?.querySelector('.compose-destination-picker');
    const pillsWrap = destRow?.querySelector('.compose-coding-agent-pills');
    expect(destRow).not.toBeNull();
    expect(picker).not.toBeNull();
    expect(pillsWrap).not.toBeNull();
    expect(picker?.nextElementSibling).toBe(pillsWrap);

    const pills = [...host.querySelectorAll<HTMLButtonElement>('.compose-coding-agent-pills button.coding-agent-pill')];
    expect(pills.map(p => p.textContent?.trim())).toEqual(['Claude Code', 'Codex', 'Pi']);
    expect(pills.map(p => p.getAttribute('aria-pressed'))).toEqual(['false', 'false', 'true']);

    await act(() => {
      pills[1].click();
    });
    expect(mockSelectAgent).toHaveBeenCalledWith(THREAD, 'codex');
  });

  it('hides the coding-agent pills when Lucidos Agent is selected', async () => {
    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="lucidos" fading={false} />, host);
    });

    expect(host.querySelector('.compose-coding-agent-pills')).toBeNull();
  });

  it('shows a disabled Pi unavailable pill when Pi is selected but not installed', async () => {
    mockPiUsable = false;
    patchComposeSelection(THREAD, { codingAgent: 'pi' });

    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
    });

    const pills = [...host.querySelectorAll<HTMLButtonElement>('.compose-coding-agent-pills button.coding-agent-pill')];
    expect(pills.map(p => p.textContent?.trim())).toEqual(['Claude Code', 'Codex', 'Pi unavailable']);
    expect(pills[2].disabled).toBe(true);
    expect(pills[2].getAttribute('aria-pressed')).toBe('true');
  });

  it('rechecks Pi usability when opening the destination picker on a coding target', async () => {
    await act(() => {
      render(<ComposeDestinationRow threadId={THREAD} toggleMode="claude_code" fading={false} />, host);
    });

    const trigger = host.querySelector<HTMLButtonElement>('.compose-destination-picker .dropdown-trigger');
    expect(trigger).not.toBeNull();
    await act(() => {
      trigger!.click();
    });
    expect(mockRecheckPi).toHaveBeenCalledTimes(1);
  });
});
