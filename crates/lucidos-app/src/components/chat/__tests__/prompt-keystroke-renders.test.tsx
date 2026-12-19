// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { useLayoutEffect } from 'preact/hooks';
import { patchDraft, setDraft, _resetComposeDraftsForTesting } from '../../../store/composeDrafts';

const renderSpy = vi.fn(() => false);

vi.mock('../../../hooks/useComposerCompact', () => ({
  useComposerCompact: renderSpy,
}));

vi.mock('../../../store/actions/compose', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../../store/actions/compose')>();
  return {
    ...actual,
    updateCompose: (threadId: string, patch: { text?: string; image_hashes?: string[]; mode?: 'lucidos' | 'claude_code' | null }) => {
      patchDraft(threadId, patch);
    },
    ensureFocusedComposeThread: () => {
      if (focusedThreadId.value) return focusedThreadId.value;
      const id = 'draft-1';
      threadMap.value = new Map([
        ...threadMap.value,
        [id, makeThreadState(id, { meta: { state: 'composing', status: 'idle' } })],
      ]);
      focusedThreadId.value = id;
      return id;
    },
  };
});

const { PromptInput } = await import('../PromptInput');
const { focusedThreadId, threadMap } = await import('../../../store/store');
const { makeThreadState } = await import('../../../store/actions/threads-test-helpers');
const { _resetSessionBlobUrlsForTesting } = await import('../pastedImages');

let host: HTMLDivElement;

async function flush(): Promise<void> {
  await Promise.resolve();
  await new Promise((r) => setTimeout(r, 0));
}

function getTextarea(): HTMLTextAreaElement {
  const el = host.querySelector<HTMLTextAreaElement>('textarea[data-role="prompt-input"]');
  if (!el) throw new Error('textarea[data-role="prompt-input"] not found');
  return el;
}

function typeText(textarea: HTMLTextAreaElement, value: string): void {
  textarea.value = value;
  textarea.dispatchEvent(new Event('input', { bubbles: true }));
}

function seedComposingThread(id: string): void {
  threadMap.value = new Map([
    [id, makeThreadState(id, { meta: { state: 'composing', status: 'idle' } })],
  ]);
  focusedThreadId.value = id;
}

describe('PromptInput per-keystroke render stability', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    _resetComposeDraftsForTesting();
    _resetSessionBlobUrlsForTesting();
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      unobserve() {}
      disconnect() {}
    });
    vi.stubGlobal('CSS', { supports: () => false });
    Object.defineProperty(document, 'fonts', {
      value: { addEventListener: () => {}, removeEventListener: () => {} },
      configurable: true,
    });
    host = document.createElement('div');
    document.body.appendChild(host);
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    focusedThreadId.value = null;
    threadMap.value = new Map();
    _resetComposeDraftsForTesting();
    _resetSessionBlobUrlsForTesting();
    vi.unstubAllGlobals();
  });

  it('re-renders once on the first character and zero times on subsequent keystrokes', async () => {
    seedComposingThread('draft-1');
    render(<PromptInput />, host);
    await flush();

    const textarea = getTextarea();
    renderSpy.mockClear();

    typeText(textarea, 'h');
    await flush();
    expect(renderSpy.mock.calls.length).toBeGreaterThan(0);

    renderSpy.mockClear();
    typeText(textarea, 'he');
    await flush();
    typeText(textarea, 'hel');
    await flush();
    typeText(textarea, 'hell');
    await flush();
    typeText(textarea, 'hello');
    await flush();
    expect(renderSpy).toHaveBeenCalledTimes(0);
    expect(textarea.value).toBe('hello');
  });

  it('does not re-render on subsequent keystrokes when an image is attached', async () => {
    seedComposingThread('draft-1');
    setDraft('draft-1', { text: '', image_hashes: ['abc123'], mode: null });
    render(<PromptInput />, host);
    await flush();

    const textarea = getTextarea();
    renderSpy.mockClear();

    typeText(textarea, 'c');
    await flush();
    expect(renderSpy.mock.calls.length).toBeGreaterThan(0);

    renderSpy.mockClear();
    typeText(textarea, 'ca');
    await flush();
    typeText(textarea, 'cap');
    await flush();
    typeText(textarea, 'caption');
    await flush();
    expect(renderSpy).toHaveBeenCalledTimes(0);
  });

  it('updates Send button when text transitions from whitespace to non-whitespace', async () => {
    seedComposingThread('draft-1');
    render(<PromptInput />, host);
    await flush();

    const textarea = getTextarea();
    const sendButton = () => host.querySelector<HTMLButtonElement>('button[aria-label="Send message"]');
    expect(sendButton()?.disabled).toBe(true);

    typeText(textarea, '   ');
    await flush();
    expect(sendButton()?.disabled).toBe(true);

    typeText(textarea, '   a');
    await flush();
    expect(sendButton()?.disabled).toBe(false);
  });

  it('preserves the caret when typing the first character with no focused thread', async () => {
    focusedThreadId.value = null;
    threadMap.value = new Map();
    render(<PromptInput />, host);
    await flush();

    const textarea = getTextarea();
    textarea.focus();
    textarea.value = 'h';
    textarea.setSelectionRange(1, 1);
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
    await flush();

    expect(focusedThreadId.value).toBe('draft-1');
    expect(textarea.value).toBe('h');
    expect(textarea.selectionStart).toBe(1);
    expect(textarea.selectionEnd).toBe(1);
  });

  it('still syncs external draft edits and thread switches into the textarea', async () => {
    threadMap.value = new Map([
      ['draft-1', makeThreadState('draft-1', { meta: { state: 'composing', status: 'idle' } })],
      ['draft-2', makeThreadState('draft-2', { meta: { state: 'composing', status: 'idle' } })],
    ]);
    focusedThreadId.value = 'draft-1';
    setDraft('draft-2', { text: 'second draft', image_hashes: [], mode: null });

    render(<PromptInput />, host);
    await flush();
    const textarea = getTextarea();
    expect(textarea.value).toBe('');

    setDraft('draft-1', { text: 'synced from server', image_hashes: [], mode: null });
    await flush();
    expect(textarea.value).toBe('synced from server');

    focusedThreadId.value = 'draft-2';
    await flush();
    expect(textarea.value).toBe('second draft');
  });

  it('has the new thread draft in the textarea when sibling layout effects run after a switch', async () => {
    threadMap.value = new Map([
      ['draft-1', makeThreadState('draft-1', { meta: { state: 'composing', status: 'idle' } })],
      ['draft-2', makeThreadState('draft-2', { meta: { state: 'composing', status: 'idle' } })],
    ]);
    focusedThreadId.value = 'draft-1';
    setDraft('draft-2', { text: 'second draft', image_hashes: [], mode: null });

    const seenAtSiblingLayout: string[] = [];
    function SiblingMeasure() {
      const tid = focusedThreadId.value;
      useLayoutEffect(() => {
        seenAtSiblingLayout.push(getTextarea().value);
      }, [tid]);
      return null;
    }
    render(<><PromptInput /><SiblingMeasure /></>, host);
    await flush();

    focusedThreadId.value = 'draft-2';
    await flush();
    expect(seenAtSiblingLayout[seenAtSiblingLayout.length - 1]).toBe('second draft');
  });
});
