import { describe, it, expect, beforeEach } from 'vitest';
import { FALLBACK_TITLE_MAX_CHARS } from '@lucidos/engine-constants';
import { composingTitle, threadDisplayTitle } from './threadTitle';
import { makeOptimisticThreadState, PENDING_TITLE_PLACEHOLDER, type ThreadState } from '../store/thread-events';
import { _resetComposeDraftsForTesting, setDraft } from '../store/composeDrafts';

beforeEach(() => {
    _resetComposeDraftsForTesting();
});

function makeThread(opts: Partial<{
    title: string;
    state: 'composing' | 'active';
    composeText: string;
    pendingText: string;
    firstMessageText: string;
    spokenText: string;
}> = {}): ThreadState {
    const t = makeOptimisticThreadState({
        id: 'tid',
        title: opts.title ?? '',
        channel: 'chat',
        initiator: 'user',
        eventsLoaded: true,
        state: opts.state ?? 'active',
    });
    if (opts.composeText !== undefined) {
        setDraft('tid', { text: opts.composeText, image_hashes: [], mode: null });
    }
    if (opts.pendingText !== undefined) {
        t.pendingUserMessages.push({ text: opts.pendingText, eventId: 'p-1', created: new Date().toISOString() });
    }
    if (opts.firstMessageText !== undefined) {
        t.events.set(1, { type: 'MessageReceived', text: opts.firstMessageText });
    }
    if (opts.spokenText !== undefined) {
        t.events.set(2, { type: 'SpokenMessageReceived', session_id: 'sess-1', text: opts.spokenText });
    }
    return t;
}

describe('composingTitle', () => {
    it('returns "Empty draft" for empty / whitespace-only compose text', () => {
        expect(composingTitle('')).toBe('Empty draft');
        expect(composingTitle('   ')).toBe('Empty draft');
        expect(composingTitle('\n\t')).toBe('Empty draft');
    });

    it('returns trimmed text when short', () => {
        expect(composingTitle('Selecting a thread')).toBe('Selecting a thread');
        expect(composingTitle('  hi  ')).toBe('hi');
    });

    it('caps at FALLBACK_TITLE_MAX_CHARS characters', () => {
        const long = 'a'.repeat(FALLBACK_TITLE_MAX_CHARS + 20);
        const out = composingTitle(long);
        expect(out.length).toBe(FALLBACK_TITLE_MAX_CHARS);
    });

    it('appends an ellipsis when the compose text is truncated', () => {
        const long = 'a'.repeat(FALLBACK_TITLE_MAX_CHARS + 20);
        expect(composingTitle(long).endsWith('…')).toBe(true);
    });

    it('does not append an ellipsis when the compose text fits', () => {
        const typical = 'Fix the three failing tests in demo-todo. Show me the plan first.';
        expect(composingTitle(typical)).toBe(typical);
        expect(composingTitle(typical).endsWith('…')).toBe(false);
    });

    it('breaks on a word boundary instead of slicing mid-word', () => {
        const prefix = 'Fix the three failing tests in demo-todo and verify the full suite passes cleanly before every';
        const full = `${prefix} release-candidate build`;
        expect(composingTitle(full)).toBe(`${prefix}…`);
    });

    it('keeps a complete word that ends right before the cap', () => {
        const word = 'a'.repeat(FALLBACK_TITLE_MAX_CHARS - 1);
        expect(composingTitle(`${word} more words`)).toBe(`${word}…`);
    });

    it('collapses internal newlines and repeated spaces', () => {
        expect(composingTitle('Fix the three\n\tfailing   tests')).toBe('Fix the three failing tests');
    });

    it('falls back to character slicing when the only space is too early (e.g. a short word before a long path)', () => {
        const text = `Fix crates/${'a/'.repeat(60)}MobileAppHeader.tsx please`;
        const expected = Array.from(text).slice(0, FALLBACK_TITLE_MAX_CHARS - 1).join('') + '…';
        expect(composingTitle(text)).toBe(expected);
    });

    it('never splits a UTF-16 surrogate pair when character-slicing', () => {
        const text = 'a'.repeat(FALLBACK_TITLE_MAX_CHARS - 2) + '😀' + 'bc';
        expect(composingTitle(text)).toBe('a'.repeat(FALLBACK_TITLE_MAX_CHARS - 2) + '😀…');
    });
});

describe('threadDisplayTitle', () => {
    it('uses composeText preview while composing', () => {
        const t = makeThread({ state: 'composing', composeText: 'Selecting a thread' });
        expect(threadDisplayTitle(t)).toBe('Selecting a thread');
    });

    it('returns generated title when present', () => {
        const t = makeThread({ state: 'active', title: 'My LLM-named thread' });
        expect(threadDisplayTitle(t)).toBe('My LLM-named thread');
    });

    it('falls back to first pending message preview when title is empty (post-send, pre-SSE)', () => {
        const t = makeThread({ state: 'active', title: '', pendingText: 'Selecting a thread' });
        expect(threadDisplayTitle(t)).toBe('Selecting a thread');
    });

    it('falls back to first MessageReceived event preview when title is empty (post-SSE, pre-title-generation)', () => {
        const t = makeThread({ state: 'active', title: '', firstMessageText: 'Selecting a thread' });
        expect(threadDisplayTitle(t)).toBe('Selecting a thread');
    });

    it('treats PENDING_TITLE_PLACEHOLDER as no title and falls back to message preview', () => {
        const t = makeThread({ state: 'active', title: PENDING_TITLE_PLACEHOLDER, firstMessageText: 'Hello world' });
        expect(threadDisplayTitle(t)).toBe('Hello world');
    });

    it('caps message-derived titles at FALLBACK_TITLE_MAX_CHARS chars', () => {
        const long = 'b'.repeat(FALLBACK_TITLE_MAX_CHARS + 20);
        const t = makeThread({ state: 'active', title: '', firstMessageText: long });
        expect(threadDisplayTitle(t).length).toBe(FALLBACK_TITLE_MAX_CHARS);
    });

    it('appends an ellipsis to message-derived titles when truncated', () => {
        const long = 'b'.repeat(FALLBACK_TITLE_MAX_CHARS + 20);
        const t = makeThread({ state: 'active', title: '', firstMessageText: long });
        expect(threadDisplayTitle(t).endsWith('…')).toBe(true);
    });

    it('returns "Untitled Thread" only when no title and no message text exists', () => {
        const t = makeThread({ state: 'active', title: '' });
        expect(threadDisplayTitle(t)).toBe('Untitled Thread');
    });

    it('falls back to the caller spoken words on a call nobody delegated from', () => {
        const t = makeThread({ state: 'active', title: '', spokenText: 'what happened overnight' });
        expect(threadDisplayTitle(t)).toBe('what happened overnight');
    });

    it('prefers a typed first message over a later spoken one', () => {
        const t = makeThread({
            state: 'active',
            title: '',
            firstMessageText: 'typed first',
            spokenText: 'said later',
        });
        expect(threadDisplayTitle(t)).toBe('typed first');
    });

    it('treats whitespace-only meta.title as empty (defends against bad backend data)', () => {
        const t = makeThread({ state: 'active', title: '   ', firstMessageText: 'Real first message' });
        expect(threadDisplayTitle(t)).toBe('Real first message');
    });

    it('drawer/header parity: same input always produces same output (regression: header showed "Untitled Thread" briefly between send and ThreadTitleGenerated)', () => {
        const t = makeThread({ state: 'active', title: '', pendingText: 'Selecting a thread' });
        const drawerTitle = threadDisplayTitle(t);
        const headerTitle = threadDisplayTitle(t);
        expect(drawerTitle).toBe(headerTitle);
        expect(drawerTitle).toBe('Selecting a thread');
        expect(drawerTitle).not.toBe('Untitled Thread');
    });
});
