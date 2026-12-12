// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { useRef } from 'preact/hooks';
import { signal } from '@preact/signals';
import { FLIP_GAP_END_ATTR, useFlipTransitions, type FlipSection } from '../useFlipAnimation';

const ROW_HEIGHT = 50;
const VIEWPORT_HEIGHT = 500;
const FIRST_FRAME = 1234;
const CHILDREN = Array.from({ length: 40 }, (_, i) => `c${i + 1}`);
const NEXT_ROWS = ['next1', 'next2', 'next3'];
const MOUNTED_WINDOW = 20;

interface FakeAnimation {
    target: Element;
    keyframes: Keyframe[];
    calls: string[];
    startTime: number | null;
    playState: AnimationPlayState;
    resolve: () => void;
}

let host: HTMLElement;
let animations: FakeAnimation[];
let scrollOffset = 0;
const lateNext = signal<string[]>([]);
const mountedArchive = signal<string[]>(['a1']);

function LateNextRows() {
    return <>{lateNext.value.map(id => <div key={id} data-flip-id={id}>{id}</div>)}</>;
}

function ArchiveRows() {
    return <>{mountedArchive.value.map(id => <div key={id} data-flip-id={id}>{id}</div>)}</>;
}

interface FamilyDrawerProps {
    collapsed?: boolean;
    children?: string[];
    nextRows?: string[];
    deferNextMount?: boolean;
}

function FamilyDrawer({
    collapsed = false,
    children = CHILDREN,
    nextRows = NEXT_ROWS,
    deferNextMount = false,
}: FamilyDrawerProps) {
    const container = useRef<HTMLDivElement>(null);
    const savedRows = collapsed ? ['p', ...nextRows] : ['p', ...children, ...nextRows];
    const sections: FlipSection[] = [
        { name: 'saved', ids: ['__section_saved', ...savedRows] },
        { name: 'archive', ids: ['__section_archive', 'a1'] },
    ];
    useFlipTransitions(container, sections, undefined, [collapsed]);

    const windowed = !collapsed && savedRows.length > MOUNTED_WINDOW + 1;
    const mountedSaved = windowed
        ? savedRows.slice(0, MOUNTED_WINDOW + 1)
        : deferNextMount ? ['p'] : savedRows;
    const gapCount = windowed ? savedRows.length - (MOUNTED_WINDOW + 1) : 0;
    const gapEnd = windowed ? savedRows[savedRows.length - 1] : null;

    return (
        <div ref={container}>
            <div key="__section_saved" data-flip-id="__section_saved">__section_saved</div>
            <div class="drawer-section-rows">
                {mountedSaved.map(id => <div key={id} data-flip-id={id}>{id}</div>)}
                {!windowed && deferNextMount && <LateNextRows />}
                {gapEnd && (
                    <div
                        key="gap"
                        class="drawer-row-gap"
                        style={{ height: `${gapCount * ROW_HEIGHT}px` }}
                        {...{ [FLIP_GAP_END_ATTR]: gapEnd }}
                    />
                )}
            </div>
            <div key="__section_archive" data-flip-id="__section_archive">__section_archive</div>
            <ArchiveRows />
        </div>
    );
}

function layoutRect(this: HTMLElement): DOMRect {
    const container = host.firstElementChild;
    if (!container) return { top: 0, left: 0, width: 0, height: 0, bottom: 0, right: 0, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
    if (this === container || this.classList.contains('flip-disclosure-mask') || this.classList.contains('flip-departure-layer')) {
        return { top: scrollOffset, left: 0, width: 300, height: 0, bottom: scrollOffset, right: 300, x: 0, y: scrollOffset, toJSON: () => ({}) } as DOMRect;
    }
    const items = [...container.querySelectorAll<HTMLElement>(`[data-flip-id], [${FLIP_GAP_END_ATTR}]`)];
    const idx = items.indexOf(this);
    if (idx < 0) return { top: 0, left: 0, width: 0, height: 0, bottom: 0, right: 0, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
    let top = scrollOffset;
    for (let i = 0; i < idx; i++) {
        const item = items[i];
        top += item.hasAttribute(FLIP_GAP_END_ATTR) ? parseFloat(item.style.height) || 0 : ROW_HEIGHT;
    }
    const height = this.hasAttribute(FLIP_GAP_END_ATTR) ? parseFloat(this.style.height) || 0 : ROW_HEIGHT;
    return { top, left: 0, width: 300, height, bottom: top + height, right: 300, x: 0, y: top, toJSON: () => ({}) } as DOMRect;
}

function fakeAnimate(this: Element, keyframes: Keyframe[]): Animation {
    let resolve!: () => void;
    let reject!: (reason?: unknown) => void;
    let finished = new Promise<void>((r, j) => { resolve = r; reject = j; });
    finished.catch(() => {});
    const anim: FakeAnimation = { target: this, keyframes, calls: [], startTime: null, playState: 'running', resolve: () => resolve() };
    animations.push(anim);
    return {
        get finished() { return finished; },
        get playState() { return anim.playState; },
        get startTime() { return anim.startTime; },
        set startTime(time: number | null) {
            anim.startTime = time;
            anim.playState = 'running';
            anim.calls.push('start');
        },
        pause() {
            anim.playState = 'paused';
            anim.calls.push('pause');
        },
        play() {
            anim.playState = 'running';
            anim.calls.push('play');
        },
        cancel() {
            anim.playState = 'idle';
            reject(new DOMException('Animation canceled', 'AbortError'));
            finished = new Promise<void>(() => {});
        },
    } as unknown as Animation;
}

function rowOf(id: string): HTMLElement {
    return host.querySelector<HTMLElement>(`[data-flip-id="${id}"]`)!;
}

function keyframesOf(id: string): Keyframe[][] {
    const row = rowOf(id);
    return animations.filter(a => a.target === row).map(a => a.keyframes);
}

async function settle(): Promise<void> {
    await new Promise(resolve => setTimeout(resolve, 0));
}

describe('windowed long subthread family collapse and expand', () => {
    beforeEach(() => {
        animations = [];
        scrollOffset = 0;
        lateNext.value = [];
        mountedArchive.value = ['a1'];
        host = document.createElement('div');
        document.body.appendChild(host);
        vi.spyOn(window, 'innerHeight', 'get').mockReturnValue(VIEWPORT_HEIGHT);
        vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(layoutRect);
        Element.prototype.animate = fakeAnimate as typeof Element.prototype.animate;
        vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
        Object.defineProperty(document, 'timeline', { value: { currentTime: FIRST_FRAME }, configurable: true });
    });

    afterEach(() => {
        render(null, host);
        host.remove();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
        delete (document as { timeline?: unknown }).timeline;
    });

    it('smoothly slides in unmounted next siblings and keeps sections below in lockstep on collapse', async () => {
        render(<FamilyDrawer collapsed={false} />, host);
        expect(host.querySelector('[data-flip-id="next1"]')).toBeNull();

        render(<FamilyDrawer collapsed />, host);
        await settle();

        const expected = [[
            { transform: 'translate(0px, 400px)' },
            { transform: 'translate(0, 0px)' },
        ]];
        for (const id of NEXT_ROWS) {
            expect(keyframesOf(id), `${id} slides up from the roll bottom`).toEqual(expected);
            expect(rowOf(id).classList.contains('flip-animating')).toBe(true);
        }
        expect(keyframesOf('__section_archive'), 'following section slides in lockstep').toEqual(expected);
    });

    it('slides late-mounting next siblings that arrive one commit after collapse', async () => {
        render(<FamilyDrawer collapsed={false} />, host);
        render(<FamilyDrawer collapsed deferNextMount />, host);
        await settle();

        lateNext.value = NEXT_ROWS;
        await settle();

        const expected = [[
            { transform: 'translate(0px, 400px)' },
            { transform: 'translate(0, 0px)' },
        ]];
        for (const id of NEXT_ROWS) {
            expect(keyframesOf(id), `${id} joins the collapse roll`).toEqual(expected);
        }
    });

    it('accounts for scroll clamping drift when sliding unmounted next siblings on collapse', async () => {
        render(<FamilyDrawer collapsed={false} />, host);
        scrollOffset = 100;
        render(<FamilyDrawer collapsed />, host);
        await settle();

        const expected = [[
            { transform: 'translate(0px, 300px)' },
            { transform: 'translate(0, 0px)' },
        ]];
        for (const id of NEXT_ROWS) {
            expect(keyframesOf(id), `${id} starts at old rollEnd despite scroll drift`).toEqual(expected);
        }
        expect(keyframesOf('__section_archive')).toEqual(expected);
    });

    it('slides on-screen next siblings out smoothly when expand pushes them into a gap', async () => {
        render(<FamilyDrawer collapsed />, host);
        expect(host.querySelector('[data-flip-id="next1"]')).not.toBeNull();

        render(<FamilyDrawer collapsed={false} />, host);
        await settle();

        expect(host.querySelector('[data-flip-id="next1"]')).toBeNull();
        const layer = host.querySelector('.flip-departure-layer');
        expect(layer, 'departure layer holds pushed-out sibling ghosts').not.toBeNull();
        const pushedAnims = animations.filter(a => a.target.parentElement === layer);
        expect(pushedAnims).toHaveLength(NEXT_ROWS.length);
        for (const anim of pushedAnims) {
            expect(anim.keyframes).toEqual([
                { transform: 'translateY(0px)' },
                { transform: 'translateY(400px)' },
            ]);
        }

        expect(keyframesOf('__section_archive')).toEqual([[
            { transform: 'translate(0px, -2000px)' },
            { transform: 'translate(0, -1600px)' },
        ]]);

        for (const a of animations) a.resolve();
        await settle();
        expect(host.querySelector('.flip-departure-layer')).toBeNull();
    });

    it('does not animate newly mounted siblings when the collapsed anchor is above the viewport', async () => {
        scrollOffset = -200;
        render(<FamilyDrawer collapsed={false} />, host);
        render(<FamilyDrawer collapsed />, host);
        await settle();

        for (const id of NEXT_ROWS) {
            expect(keyframesOf(id), `${id} stays put below an off-screen collapse`).toEqual([]);
        }
    });

    it('hands off rows evicted one commit after expansion to synced ghosts', async () => {
        render(<FamilyDrawer collapsed />, host);
        expect(host.querySelector('[data-flip-id="a1"]')).not.toBeNull();

        render(<FamilyDrawer collapsed={false} />, host);
        await settle();

        mountedArchive.value = [];
        await settle();

        expect(host.querySelector('[data-flip-id="a1"]')).toBeNull();
        const layers = [...host.querySelectorAll('.flip-departure-layer')];
        expect(layers).toHaveLength(2);
        const lateLayer = layers[1];
        const lateAnims = animations.filter(a => a.target.parentElement === lateLayer);
        expect(lateAnims).toHaveLength(1);
        expect(lateAnims[0].keyframes).toEqual([
            { transform: 'translateY(0px)' },
            { transform: 'translateY(400px)' },
        ]);
        expect(lateAnims[0].startTime).toBe(FIRST_FRAME);
    });

    it('keeps late-evicted ghost position stable when the drawer scrolls mid-roll and reclaims it on remount', async () => {
        render(<FamilyDrawer collapsed />, host);
        const initialArchiveTop = rowOf('a1').getBoundingClientRect().top;

        render(<FamilyDrawer collapsed={false} />, host);
        await settle();

        scrollOffset = -300;
        mountedArchive.value = [];
        await settle();

        const layers = [...host.querySelectorAll('.flip-departure-layer')];
        const lateLayer = layers[layers.length - 1];
        const ghost = lateLayer.firstElementChild as HTMLElement;
        expect(ghost).not.toBeNull();
        expect(ghost.style.top).toBe(`${initialArchiveTop}px`);

        mountedArchive.value = ['a1'];
        await settle();

        expect(ghost.isConnected, 'reclaimed ghost is removed when live row remounts').toBe(false);
        expect(rowOf('a1').classList.contains('flip-animating')).toBe(true);

        for (const a of animations) {
            if (a.playState !== 'idle') a.resolve();
        }
        await settle();
        expect(host.querySelector('.flip-disclosure-mask')).toBeNull();
        expect(host.querySelector('.flip-departure-layer')).toBeNull();
    });

    it('hands off an initially evicted ghost to its remounted row, or drops it when scrolled above view', async () => {
        render(<FamilyDrawer collapsed />, host);
        render(<FamilyDrawer collapsed={false} />, host);
        await settle();

        const layer = host.querySelector('.flip-departure-layer')!;
        const initialGhosts = [...layer.children] as HTMLElement[];
        expect(initialGhosts).toHaveLength(NEXT_ROWS.length);

        const sectionRows = host.querySelector('.drawer-section-rows')!;
        const remountedInView = document.createElement('div');
        remountedInView.dataset.flipId = 'next1';
        sectionRows.appendChild(remountedInView);
        await settle();

        expect(initialGhosts[0].isConnected, 'ghost is reclaimed when live row takes over').toBe(false);
        expect(remountedInView.style.opacity).toBe('');
        const handoffAnims = animations.filter(a => a.target === remountedInView);
        expect(handoffAnims).toHaveLength(1);
        expect(handoffAnims[0].startTime).toBe(FIRST_FRAME);

        scrollOffset = -1000;
        const remountedScrolledPast = document.createElement('div');
        remountedScrolledPast.dataset.flipId = 'next2';
        sectionRows.appendChild(remountedScrolledPast);
        await settle();

        expect(initialGhosts[1].isConnected, 'offscreen ghost is reclaimed without hiding scrolled-to row').toBe(false);
        expect(remountedScrolledPast.style.opacity).toBe('');
        expect(keyframesOf('next2')).toEqual([]);
    });

    it('pushes sibling ghosts by only the remaining distance when reversing a collapse mid-roll', async () => {
        vi.stubGlobal('DOMMatrixReadOnly', class {
            m42: number;
            constructor(transform: string) {
                const match = /translateY\((-?\d+(?:\.\d+)?)px\)/.exec(transform);
                this.m42 = match ? Number(match[1]) : 0;
            }
        });
        const realGetComputedStyle = window.getComputedStyle.bind(window);
        let midRollLift = 0;
        vi.spyOn(window, 'getComputedStyle').mockImplementation((el: Element, pseudo?: string | null) => {
            const style = realGetComputedStyle(el, pseudo);
            if (midRollLift !== 0 && el instanceof HTMLElement && NEXT_ROWS.includes(el.dataset.flipId ?? '')) {
                return { ...style, transform: `translateY(${midRollLift}px)`, opacity: '1' } as CSSStyleDeclaration;
            }
            return style;
        });

        render(<FamilyDrawer collapsed={false} />, host);
        render(<FamilyDrawer collapsed />, host);
        await settle();

        midRollLift = 200;
        animations = [];
        render(<FamilyDrawer collapsed={false} />, host);
        await settle();

        const layer = host.querySelector('.flip-departure-layer');
        expect(layer).not.toBeNull();
        const pushedAnims = animations.filter(a => a.target.parentElement === layer);
        expect(pushedAnims).toHaveLength(NEXT_ROWS.length);
        for (const anim of pushedAnims) {
            expect(anim.keyframes).toEqual([
                { transform: 'translateY(0px)' },
                { transform: 'translateY(200px)' },
            ]);
        }
    });
});
