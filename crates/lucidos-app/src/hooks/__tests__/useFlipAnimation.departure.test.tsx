// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { useRef } from 'preact/hooks';
import { useFlipTransitions, type FlipSection } from '../useFlipAnimation';

const ROW_HEIGHT = 50;

interface FakeAnimation {
    target: Element;
    keyframes: Keyframe[];
    cancelled: boolean;
    finish: () => void;
}

let host: HTMLElement;
let animations: FakeAnimation[];

function Drawer({ ids, archive = [] }: { ids: string[]; archive?: string[] }) {
    const container = useRef<HTMLDivElement>(null);
    const sections: FlipSection[] = [{ name: 'current', ids }, { name: 'archive', ids: archive }];
    useFlipTransitions(container, sections);
    return (
        <div ref={container} class="thread-drawer-rows">
            {[...ids, ...archive].map(id => <div key={id} data-flip-id={id}>{id}</div>)}
        </div>
    );
}

function rowRect(this: HTMLElement): DOMRect {
    const id = this.dataset.flipId;
    const rows = id ? [...this.parentElement!.querySelectorAll<HTMLElement>('[data-flip-id]')] : [];
    const top = id ? rows.indexOf(this) * ROW_HEIGHT : 0;
    const height = id ? ROW_HEIGHT : 0;
    return { top, left: 0, width: id ? 300 : 0, height, bottom: top + height, right: 300, x: 0, y: top, toJSON: () => ({}) } as DOMRect;
}

function fakeAnimate(this: Element, keyframes: Keyframe[]): Animation {
    let resolve!: () => void;
    let reject!: (e: unknown) => void;
    const finished = new Promise<void>((res, rej) => { resolve = res; reject = rej; });
    finished.catch(() => {});
    const record: FakeAnimation = { target: this, keyframes, cancelled: false, finish: () => resolve() };
    animations.push(record);
    return {
        finished,
        startTime: null,
        pause() {},
        play() {},
        cancel() {
            record.cancelled = true;
            reject(new DOMException('cancelled', 'AbortError'));
        },
    } as unknown as Animation;
}

async function nextFrame(): Promise<void> {
    await new Promise(resolve => setTimeout(resolve, 0));
}

describe('a departing row copy', () => {
    beforeEach(() => {
        animations = [];
        host = document.createElement('div');
        document.body.appendChild(host);
        vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(rowRect);
        Element.prototype.animate = fakeAnimate as typeof Element.prototype.animate;
        vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    });

    afterEach(() => {
        render(null, host);
        host.remove();
        Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' });
        vi.useRealTimers();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('finishes its exit when a newer batch starts, then goes', async () => {
        render(<Drawer ids={['a', 'b', 'c']} />, host);
        render(<Drawer ids={['a', 'c']} />, host);

        const layer = host.querySelector('.flip-departure-layer');
        expect(layer, 'archiving b mounts a departure layer').not.toBeNull();
        const exit = animations.find(a => layer!.contains(a.target))!;
        const slide = animations.find(a => (a.target as HTMLElement).dataset?.flipId === 'c')!;
        expect(exit, 'the copy of b animates').toBeDefined();
        expect(slide, 'c slides up into the gap').toBeDefined();

        render(<Drawer ids={['n', 'a', 'c']} />, host);
        await nextFrame();

        expect(slide.cancelled, 'the newer batch takes over the slide').toBe(true);
        expect(exit.cancelled, 'the exit runs on').toBe(false);
        expect(layer!.isConnected, 'the copy stays on screen').toBe(true);

        exit.finish();
        await nextFrame();
        expect(layer!.isConnected, 'the layer goes once its exit ends').toBe(false);
    });

    it('folds a thread that changes sections where it stood, and never flies it there', () => {
        render(<Drawer ids={['a', 'b', 'c']} />, host);
        render(<Drawer ids={['a', 'c']} archive={['b']} />, host);

        const layer = host.querySelector('.flip-departure-layer');
        expect(layer, 'b leaves its old place as a copy').not.toBeNull();
        const exit = animations.find(a => layer!.contains(a.target))!;
        expect(exit.keyframes[exit.keyframes.length - 1].transform, 'the copy folds up').toBe('scaleY(0)');
        const arrival = animations.filter(a => (a.target as HTMLElement).dataset?.flipId === 'b');
        expect(arrival, 'b animates once, in its new section').toHaveLength(1);
        expect(arrival[0].keyframes.map(k => k.transform), 'b fades in without moving').toEqual([undefined, undefined]);
    });

    it('gives way to a moved thread that comes back to the section it left', async () => {
        render(<Drawer ids={['a', 'b', 'c']} />, host);
        render(<Drawer ids={['a', 'c']} archive={['b']} />, host);
        const layer = host.querySelector('.flip-departure-layer')!;
        const exit = animations.find(a => layer.contains(a.target))!;

        render(<Drawer ids={['n', 'a', 'c']} archive={['b']} />, host);
        await nextFrame();
        expect(exit.cancelled, 'the exit runs on while b stays moved').toBe(false);

        render(<Drawer ids={['n', 'a', 'b', 'c']} />, host);
        await nextFrame();
        expect(exit.cancelled, 'the copy stops leaving').toBe(true);
        expect(layer.isConnected, 'and goes, so b shows once').toBe(false);
    });

    it('leaves a thread alone when its new section draws it where it stood', () => {
        render(<Drawer ids={['a', 'b']} />, host);
        render(<Drawer ids={['a']} archive={['b']} />, host);

        expect(host.querySelector('.flip-departure-layer')).toBeNull();
        expect(animations.filter(a => (a.target as HTMLElement).dataset?.flipId === 'b')).toHaveLength(0);
    });

    it('gives way to its own row when that row comes back mid-exit', async () => {
        render(<Drawer ids={['a', 'b', 'c']} />, host);
        render(<Drawer ids={['a', 'c']} />, host);
        const layer = host.querySelector('.flip-departure-layer')!;
        const exit = animations.find(a => layer.contains(a.target))!;

        render(<Drawer ids={['a', 'b', 'c']} />, host);
        await nextFrame();

        expect(exit.cancelled, 'the copy stops leaving').toBe(true);
        expect(layer.isConnected, 'and goes, so b shows once').toBe(false);
    });

    it('skips mounting departure layers and animations while the document is hidden', () => {
        Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' });
        render(<Drawer ids={['a', 'b', 'c']} />, host);
        render(<Drawer ids={['a', 'c']} />, host);
        render(<Drawer ids={['c']} />, host);

        expect(host.querySelector('.flip-departure-layer')).toBeNull();
        expect(animations).toHaveLength(0);
    });

    it('clears in-flight departure layers and animations when the document becomes hidden', () => {
        render(<Drawer ids={['a', 'b', 'c']} />, host);
        render(<Drawer ids={['a', 'c']} />, host);

        const layer = host.querySelector('.flip-departure-layer')!;
        const exit = animations.find(a => layer.contains(a.target))!;
        const slide = animations.find(a => (a.target as HTMLElement).dataset?.flipId === 'c')!;
        expect(layer.isConnected).toBe(true);

        Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' });
        document.dispatchEvent(new Event('visibilitychange'));

        expect(exit.cancelled, 'the departure copy cancels on hide').toBe(true);
        expect(slide.cancelled, 'the sibling slide cancels on hide').toBe(true);
        expect(host.querySelector('.flip-departure-layer'), 'the departure layer is removed').toBeNull();
    });

    it('clears stacked departure layers when requestAnimationFrame is suspended while visible', async () => {
        vi.useFakeTimers();
        vi.stubGlobal('requestAnimationFrame', () => 1);
        vi.stubGlobal('cancelAnimationFrame', () => {});

        render(<Drawer ids={['a', 'b', 'c']} />, host);
        render(<Drawer ids={['a', 'c']} />, host);
        render(<Drawer ids={['c']} />, host);

        expect(host.querySelectorAll('.flip-departure-layer')).toHaveLength(2);

        await vi.advanceTimersByTimeAsync(300);

        expect(host.querySelectorAll('.flip-departure-layer')).toHaveLength(0);
        expect(animations.every(a => a.cancelled)).toBe(true);
    });
});
