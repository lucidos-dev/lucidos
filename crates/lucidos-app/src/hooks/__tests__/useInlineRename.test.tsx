// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { useInlineRename } from '../useInlineRename';

let host: HTMLElement;
let rename: ReturnType<typeof vi.fn>;
let hook: ReturnType<typeof useInlineRename>;

function Probe({ served }: { served: string }) {
  hook = useInlineRename(served, rename as (next: string) => Promise<unknown>);
  return (
    <input
      ref={hook.inputRef}
      value={hook.draft}
      onInput={(e) => hook.setDraft((e.currentTarget as HTMLInputElement).value)}
    />
  );
}

function field(): HTMLInputElement {
  const el = host.querySelector('input');
  if (!el) throw new Error('the probe field is not rendered');
  return el;
}

async function settle(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

async function waitFor(done: () => boolean, budgetMs = 1000): Promise<void> {
  for (let waited = 0; waited < budgetMs; waited += 10) {
    if (done()) return;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

describe('useInlineRename', () => {
  beforeEach(() => {
    rename = vi.fn(async () => true);
    host = document.createElement('div');
    document.body.appendChild(host);
    render(<Probe served="Nightly CI" />, host);
  });

  afterEach(() => {
    render(null, host);
    document.body.innerHTML = '';
  });

  it('focuses and selects the field inside the call that opens it', () => {
    hook.open();

    expect(document.activeElement).toBe(field());
  });

  it('commits once, however many times Enter and blur arrive', async () => {
    hook.open();
    await settle();
    hook.setDraft('Nightly');
    await settle();

    const commit = hook.commit;
    await Promise.all([commit(), commit()]);
    await settle();
    await commit();

    expect(rename).toHaveBeenCalledTimes(1);
    expect(rename).toHaveBeenCalledWith('Nightly');
  });

  it('calls nothing for an empty or unchanged draft, and closes', async () => {
    hook.open();
    await settle();
    hook.setDraft('   ');
    await settle();

    await hook.commit();
    await settle();

    expect(rename).not.toHaveBeenCalled();
    expect(hook.renaming).toBe(false);
  });

  it('closes the field after a rejection and permits another attempt', async () => {
    rename.mockRejectedValueOnce(new Error('engine said no'));
    hook.open();
    await settle();
    hook.setDraft('Nightly');
    await settle();

    await expect(hook.commit()).rejects.toThrow('engine said no');
    await waitFor(() => hook.draft === 'Nightly CI');

    expect(hook.renaming).toBe(false);
    expect(hook.draft).toBe('Nightly CI');

    hook.open();
    await settle();
    hook.setDraft('Nightly again');
    await settle();
    await hook.commit();
    expect(rename).toHaveBeenCalledTimes(2);
    expect(rename).toHaveBeenLastCalledWith('Nightly again');
  });

  it('follows the served value while idle, and holds the draft while open', async () => {
    render(<Probe served="Nightly" />, host);
    await waitFor(() => hook.draft === 'Nightly');
    expect(hook.draft).toBe('Nightly');

    hook.open();
    await settle();
    hook.setDraft('My own name');
    await settle();
    render(<Probe served="Renamed elsewhere" />, host);
    await settle();

    expect(hook.draft).toBe('My own name');
  });
});
