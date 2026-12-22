// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { h, render, type RefObject } from 'preact';
import { useRef } from 'preact/hooks';
import { act } from 'preact/test-utils';
import { useScrollMemory } from './useScrollMemory';
import { classifyScroll } from '../components/chat/scrollObservers';


const KEY = 'scroll-memory-paused-test';

let element: HTMLDivElement | null = null;

function Harness({ paused }: { paused: boolean }) {
    const ref = useRef<HTMLDivElement>(null);
    useScrollMemory(ref as RefObject<HTMLElement>, KEY, { paused });
    return h('div', {
        ref: (el: HTMLDivElement | null) => {
            ref.current = el;
            element = el;
        },
    });
}

function scrollable(el: HTMLDivElement) {
    let top = 0;
    Object.defineProperty(el, 'scrollTop', { get: () => top, set: (v: number) => { top = v; }, configurable: true });
    Object.defineProperty(el, 'scrollHeight', { get: () => 5000, configurable: true });
    Object.defineProperty(el, 'clientHeight', { get: () => 800, configurable: true });
}

function scrollTo(el: HTMLDivElement, top: number) {
    el.scrollTop = top;
    el.dispatchEvent(new Event('scroll'));
}

const pastSave = () => new Promise(resolve => setTimeout(resolve, 250));

describe('useScrollMemory pause', () => {
    let container: HTMLDivElement;

    beforeEach(() => {
        localStorage.clear();
        container = document.createElement('div');
        document.body.appendChild(container);
    });

    afterEach(() => {
        act(() => render(null, container));
        container.remove();
        element = null;
    });

    it('keeps the saved place when the paused render clamps the offset before the effect detaches', async () => {
        act(() => render(h(Harness, { paused: true }), container));
        scrollable(element!);
        act(() => render(h(Harness, { paused: false }), container));

        scrollTo(element!, 900);
        await pastSave();
        expect(localStorage.getItem(KEY)).toBe('900');

        render(h(Harness, { paused: true }), container);
        scrollTo(element!, 0);
        await pastSave();

        expect(localStorage.getItem(KEY)).toBe('900');
    });
});

function HeldHarness({ held, paused = false, resetOnEmpty = false }: { held: boolean; paused?: boolean; resetOnEmpty?: boolean }) {
    const ref = useRef<HTMLDivElement>(null);
    useScrollMemory(ref as RefObject<HTMLElement>, KEY, { placementHeld: held, paused, resetOnEmpty });
    return h('div', {
        ref: (el: HTMLDivElement | null) => {
            ref.current = el;
            element = el;
        },
    });
}

describe('useScrollMemory held placement', () => {
    let container: HTMLDivElement;

    beforeEach(() => {
        localStorage.clear();
        localStorage.setItem(KEY, '900');
        container = document.createElement('div');
        document.body.appendChild(container);
    });

    afterEach(() => {
        act(() => render(null, container));
        container.remove();
        element = null;
    });

    function mountHeld() {
        act(() => render(h(HeldHarness, { held: true }), container));
        scrollable(element!);
        return element!;
    }

    it('places the saved position once the hold lifts', () => {
        const el = mountHeld();
        act(() => render(h(HeldHarness, { held: false }), container));
        expect(el.scrollTop).toBe(900);
    });

    it('leaves a reader who scrolled during the hold where they are', () => {
        const el = mountHeld();
        el.dispatchEvent(new Event('wheel'));
        scrollTo(el, 300);
        act(() => render(h(HeldHarness, { held: false }), container));
        expect(el.scrollTop).toBe(300);
    });

    it('saves where a reader who scrolled during the hold stops', async () => {
        const el = mountHeld();
        el.dispatchEvent(new Event('wheel'));
        scrollTo(el, 300);
        await pastSave();
        expect(localStorage.getItem(KEY)).toBe('300');
    });

    it('ignores input outside the transcript during the hold', () => {
        const el = mountHeld();
        document.body.dispatchEvent(new Event('pointerdown'));
        act(() => render(h(HeldHarness, { held: false }), container));
        expect(el.scrollTop).toBe(900);
    });

    it('places a transcript with no saved position at once, without waiting for the hold', async () => {
        localStorage.removeItem(KEY);
        const el = mountHeld();
        scrollTo(el, 300);
        await pastSave();
        expect(localStorage.getItem(KEY)).toBe('300');
    });

    it('parks a transcript that resets on empty with a placement write while the hold waits', () => {
        act(() => render(h(HeldHarness, { held: true, paused: true, resetOnEmpty: true }), container));
        const el = element!;
        scrollable(el);
        el.scrollTop = 400;
        act(() => render(h(HeldHarness, { held: true, paused: false, resetOnEmpty: true }), container));
        expect(el.scrollTop).toBe(0);
        expect(classifyScroll(el).onLastWrite).toBe(true);
    });
});
