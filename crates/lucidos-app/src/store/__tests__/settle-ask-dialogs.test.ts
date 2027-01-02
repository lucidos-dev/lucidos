import { describe, it, expect, afterEach, vi } from 'vitest';
import {
  confirmState, promptState, registerAskDialogChunk, settleConfirm, settlePrompt, showConfirm, showPrompt,
} from '../store';
import { endRun, startRun } from '../workspaceRun';
import { createWorkspaceState } from '../workspaceState';

function coldChunk() {
  let finish: (loaded: boolean) => void = () => {};
  let loaded = false;
  const arrival = new Promise<boolean>((resolve) => { finish = resolve; });
  return {
    gate: { preload: () => arrival.then((ok) => { loaded = ok; return ok; }), isLoaded: () => loaded },
    land: (ok: boolean) => finish(ok),
  };
}

const settle = () => new Promise((r) => setTimeout(r, 0));

afterEach(() => registerAskDialogChunk(null));

describe('settling the ask dialogs', () => {
  it('answers a waiting confirm and closes it', async () => {
    const answer = showConfirm('Delete it?', 'Delete', { variant: 'danger' });
    expect(confirmState.value.visible).toBe(true);
    settleConfirm(false);
    await expect(answer).resolves.toBe(false);
    expect(confirmState.value.visible).toBe(false);
  });

  it('answers a waiting prompt and closes it', async () => {
    const answer = showPrompt('Name it');
    expect(promptState.value.visible).toBe(true);
    settlePrompt(null);
    await expect(answer).resolves.toBeNull();
    expect(promptState.value.visible).toBe(false);
  });
});

describe('a dialog whose chunk is still on its way', () => {
  it('turns visible only once the chunk lands', async () => {
    const chunk = coldChunk();
    registerAskDialogChunk(chunk.gate);
    const answer = showConfirm('Delete it?', 'Delete', { variant: 'danger' });
    expect(confirmState.value.visible, 'no visible state with nothing to draw it').toBe(false);
    chunk.land(true);
    await settle();
    expect(confirmState.value.visible).toBe(true);
    settleConfirm(true);
    await expect(answer).resolves.toBe(true);
  });

  it('declines a waiting call that a later one replaced', async () => {
    const chunk = coldChunk();
    registerAskDialogChunk(chunk.gate);
    const first = showPrompt('First');
    const second = showPrompt('Second');
    chunk.land(true);
    await expect(first).resolves.toBeNull();
    await settle();
    expect(promptState.value.message).toBe('Second');
    settlePrompt('named');
    await expect(second).resolves.toBe('named');
  });

  it('declines when the chunk cannot load, and never turns visible', async () => {
    const chunk = coldChunk();
    registerAskDialogChunk(chunk.gate);
    const answer = showConfirm('Delete it?', 'Delete', { variant: 'danger' });
    chunk.land(false);
    await expect(answer).resolves.toBe(false);
    expect(confirmState.value.visible).toBe(false);
  });
});

describe('a page that leaves its workspace with a dialog open', () => {
  const leave = () => {
    endRun();
    createWorkspaceState();
    startRun();
  };

  it('closes the dialog and never continues what asked', async () => {
    const after = vi.fn();
    void showConfirm('Delete it?', 'Delete', { variant: 'danger' }).then(after, after);
    void showPrompt('Name it').then(after, after);
    const { resolve } = confirmState.value;
    leave();
    expect([confirmState.value.visible, promptState.value.visible]).toEqual([false, false]);
    resolve?.(true);
    await settle();
    expect(after).not.toHaveBeenCalled();
  });

  it('never shows a dialog whose chunk lands afterwards', async () => {
    const chunk = coldChunk();
    registerAskDialogChunk(chunk.gate);
    const after = vi.fn();
    void showConfirm('Delete it?', 'Delete', { variant: 'danger' }).then(after, after);
    leave();
    chunk.land(true);
    await settle();
    expect(confirmState.value.visible).toBe(false);
    expect(after).not.toHaveBeenCalled();
  });
});
