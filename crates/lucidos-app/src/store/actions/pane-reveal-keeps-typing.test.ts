// @vitest-environment jsdom
import { describe, it, expect, afterEach } from 'vitest';
import { focusedPane, splitRatio, toasts } from '../store';
import { dashboardRailShown } from '../dashboardRail';
import { holdFocusedPaneWhileTyping, releaseTypingHold, revealContentPane } from './pane';
import { drawnSplitRatio, layoutGeometry } from '../../components/layout/drawnLayout';

const OFFER = 'Opened Permissions settings in the Canvas (requested by an app)';

describe('revealContentPane while the reader types in another pane', () => {
  afterEach(() => {
    document.body.innerHTML = '';
    focusedPane.value = 'thread';
  });

  function panes(): { prompt: HTMLTextAreaElement; button: HTMLButtonElement } {
    document.body.innerHTML = `
      <div class="pane-thread"><textarea></textarea><button>Send</button></div>
      <div class="pane-content"></div>`;
    splitRatio.value = 0.5;
    return { prompt: document.querySelector('textarea')!, button: document.querySelector('button')! };
  }

  it('an agent navigation keeps the marker with the text field', () => {
    panes().prompt.focus();
    holdFocusedPaneWhileTyping(OFFER);
    revealContentPane();
    expect(focusedPane.value).toBe('thread');
  });

  it('the reader\'s own navigation from the prompt still moves the marker', () => {
    panes().prompt.focus();
    revealContentPane();
    expect(focusedPane.value).toBe('content');
  });

  it('an agent navigation still moves the marker when focus is on a plain control', () => {
    panes().button.focus();
    holdFocusedPaneWhileTyping(OFFER);
    revealContentPane();
    expect(focusedPane.value).toBe('content');
  });

  it('a released hold does not catch the reader\'s later reveal', () => {
    panes().prompt.focus();
    holdFocusedPaneWhileTyping(OFFER);
    releaseTypingHold();
    revealContentPane();
    expect(focusedPane.value).toBe('content');
  });

  function withYieldedCanvas(body: () => void): void {
    const floors = { minThreadPx: 400, minContentPx: 300, drawerPx: 300, railPx: 360 };
    const railWasShown = dashboardRailShown.value;
    dashboardRailShown.value = false;
    layoutGeometry.value = { windowPx: 600, floors, dividerPx: 3 };
    try {
      body();
    } finally {
      layoutGeometry.value = null;
      dashboardRailShown.value = railWasShown;
      toasts.value = [];
    }
  }

  it('an agent navigation never swaps out the pane the reader types in', () => withYieldedCanvas(() => {
    panes().prompt.focus();
    holdFocusedPaneWhileTyping(OFFER);
    revealContentPane();
    expect(splitRatio.value).toBe(0.5);
    expect(drawnSplitRatio.value).toBe(1);
  }));

  it('a held reveal into a yielded Canvas offers the view instead of dropping it', () => withYieldedCanvas(() => {
    panes().prompt.focus();
    holdFocusedPaneWhileTyping(OFFER);
    revealContentPane();
    const offer = toasts.value.find((toast) => toast.message === OFFER);
    expect(offer?.action?.label).toBe('Show');
    offer!.action!.onClick();
    expect(splitRatio.value).toBe(0);
    expect(focusedPane.value).toBe('content');
    expect(toasts.value.some((toast) => toast.message === OFFER)).toBe(false);
  }));

  it('the reader\'s own reveal withdraws a held offer', () => withYieldedCanvas(() => {
    panes().prompt.focus();
    holdFocusedPaneWhileTyping(OFFER);
    revealContentPane();
    revealContentPane();
    expect(toasts.value.some((toast) => toast.message === OFFER)).toBe(false);
  }));

  it('a held reveal that fits beside the field offers nothing', () => {
    panes().prompt.focus();
    holdFocusedPaneWhileTyping(OFFER);
    revealContentPane();
    expect(toasts.value.some((toast) => toast.message === OFFER)).toBe(false);
  });

  it('a hold is spent by one reveal', () => {
    panes().prompt.focus();
    holdFocusedPaneWhileTyping(OFFER);
    revealContentPane();
    focusedPane.value = 'thread';
    revealContentPane();
    expect(focusedPane.value).toBe('content');
  });
});
