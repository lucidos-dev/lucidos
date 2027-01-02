import { describe, it, expect, beforeEach, afterEach } from 'vitest';

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as any).HTMLElement = class HTMLElement {};
}
if (typeof globalThis.requestAnimationFrame === 'undefined') {
  (globalThis as any).requestAnimationFrame = (cb: any) => { cb(0); return 0; };
  (globalThis as any).cancelAnimationFrame = () => {};
}

import { mockContainer, mockTranscript } from './scroll-test-helpers';
import {
  clearPendingEventScroll,
  holdAcrossRelayout,
  makeScrollObservers,
  markNavigationScroll,
  readerGestureForTest,
  setFollowLiveEdge,
} from '../scrollState';

const IDS = ['t0', 't1', 't2', 't3', 't4', 't5'];
const T2_BLOCKS = [20, 100, 1000, 200];
const READ_BLOCK = 2;
const IMAGE_BLOCK = 0;
const IMAGE_GROWTH = 280;

describe('a late image above an unarmed reader', () => {
  let origRO: unknown;
  let origMO: unknown;

  beforeEach(() => {
    setFollowLiveEdge(false);
    clearPendingEventScroll();
    origRO = (globalThis as any).ResizeObserver;
    origMO = (globalThis as any).MutationObserver;
    class Inert { observe() {} disconnect() {} takeRecords() { return []; } }
    (globalThis as any).ResizeObserver = Inert;
    (globalThis as any).MutationObserver = Inert;
  });
  afterEach(() => {
    readerGestureForTest(null, false);
    setFollowLiveEdge(false);
    (globalThis as any).ResizeObserver = origRO;
    (globalThis as any).MutationObserver = origMO;
  });

  function readerRestsAt(scrollTop: number) {
    const el = mockTranscript({ ids: IDS, turnHeight: 400, blocks: { t2: [...T2_BLOCKS] } });
    const observers = makeScrollObservers(el as unknown as HTMLElement);
    readerGestureForTest(el as unknown as HTMLElement);
    el.scrollTop = scrollTop;
    observers.onScroll();
    readerGestureForTest(null, false);
    return { el, ...observers };
  }

  it('holds the line when an image grows above it in the same turn', () => {
    const { el, onResize, detachGestures } = readerRestsAt(1320);
    const lineBefore = el.blockRelTop('t2', READ_BLOCK);

    el.setBlockHeight('t2', IMAGE_BLOCK, T2_BLOCKS[IMAGE_BLOCK] + IMAGE_GROWTH);
    onResize();

    expect(el.scrollTop).toBe(1320 + IMAGE_GROWTH);
    expect(el.blockRelTop('t2', READ_BLOCK)).toBe(lineBefore);
    detachGestures();
  });

  it('holds the line when a scroll event lands between the growth and its resize', () => {
    const { el, onScroll, onResize, detachGestures } = readerRestsAt(1320);
    const lineBefore = el.blockRelTop('t2', READ_BLOCK);

    el.setBlockHeight('t2', IMAGE_BLOCK, T2_BLOCKS[IMAGE_BLOCK] + IMAGE_GROWTH);
    onScroll();
    onResize();

    expect(el.scrollTop).toBe(1320 + IMAGE_GROWTH);
    expect(el.blockRelTop('t2', READ_BLOCK)).toBe(lineBefore);
    detachGestures();
  });

  it('holds the line when the scroll position settles one pixel off its record', () => {
    const { el, onResize, detachGestures } = readerRestsAt(1320);
    const lineBefore = el.blockRelTop('t2', READ_BLOCK);

    markNavigationScroll(el, 1321);
    el.setBlockHeight('t2', IMAGE_BLOCK, T2_BLOCKS[IMAGE_BLOCK] + IMAGE_GROWTH);
    onResize();

    expect(el.scrollTop).toBe(1320 + IMAGE_GROWTH);
    expect(el.blockRelTop('t2', READ_BLOCK)).toBe(lineBefore);
    detachGestures();
  });

  it('leaves a small drag alone: a 2px scroll is a scroll, not growth', () => {
    const { el, onScroll, detachGestures } = readerRestsAt(1320);

    el.scrollTop = 1322;
    onScroll();

    expect(el.scrollTop).toBe(1322);
    detachGestures();
  });

  it('holds the line when an image grows in an earlier turn', () => {
    const { el, onResize, detachGestures } = readerRestsAt(1320);
    const lineBefore = el.blockRelTop('t2', READ_BLOCK);

    el.setTurnHeightOf('t0', 400 + IMAGE_GROWTH);
    onResize();

    expect(el.scrollTop).toBe(1320 + IMAGE_GROWTH);
    expect(el.blockRelTop('t2', READ_BLOCK)).toBe(lineBefore);
    detachGestures();
  });

  it('keeps an explicit placement made before the resize and its scroll event', () => {
    const { el, onResize, detachGestures } = readerRestsAt(1320);
    markNavigationScroll(el, 400);
    el.setTurnHeightOf('t0', 400 + IMAGE_GROWTH);
    onResize();

    expect(el.scrollTop).toBe(400);
    detachGestures();
  });

  it('keeps Scroll to top at the top when older turns draw after a same-offset placement', () => {
    const viewport = mockContainer({ scrollHeight: 2400 });
    let inserted = false;
    const turn = (offset: () => number) => ({
      getBoundingClientRect: () => ({
        top: viewport.getBoundingClientRect().top + offset() - viewport.scrollTop,
        height: 400,
      }),
    });
    const older = turn(() => 0);
    const first = turn(() => inserted ? 400 : 0);
    const el = Object.assign(viewport, { children: [first] });
    const scroller = el as unknown as HTMLElement;
    const { onResize, detachGestures } = makeScrollObservers(scroller);
    onResize();

    markNavigationScroll(scroller, 0);
    inserted = true;
    el.children.unshift(older);
    onResize();

    expect(el.scrollTop).toBe(0);
    detachGestures();
  });

  it('keeps Scroll to top at the top when WebKit settles the placement one pixel down', () => {
    const viewport = mockContainer({ scrollHeight: 2400 });
    let inserted = false;
    const turn = (offset: () => number) => ({
      getBoundingClientRect: () => ({
        top: viewport.getBoundingClientRect().top + offset() - viewport.scrollTop,
        height: 400,
      }),
    });
    const older = turn(() => 0);
    const first = turn(() => inserted ? 400 : 0);
    const el = Object.assign(viewport, { children: [first] });
    const scroller = el as unknown as HTMLElement;
    const { onResize, detachGestures } = makeScrollObservers(scroller);
    onResize();

    markNavigationScroll(scroller, 1);
    inserted = true;
    el.children.unshift(older);
    onResize();

    expect(el.scrollTop).toBe(1);
    detachGestures();
  });

  it('keeps Scroll to top at the top when a small scroll follows a same-offset placement over new turns', () => {
    const viewport = mockContainer({ scrollHeight: 2400 });
    let inserted = false;
    const turn = (offset: () => number) => ({
      getBoundingClientRect: () => ({
        top: viewport.getBoundingClientRect().top + offset() - viewport.scrollTop,
        height: 400,
      }),
    });
    const older = turn(() => 0);
    const first = turn(() => inserted ? 400 : 0);
    const el = Object.assign(viewport, { children: [first] });
    const scroller = el as unknown as HTMLElement;
    const { onScroll, onResize, detachGestures } = makeScrollObservers(scroller);
    onResize();

    inserted = true;
    el.children.unshift(older);
    markNavigationScroll(scroller, 0);
    el.scrollTop = 2;
    onScroll();

    expect(el.scrollTop).toBe(2);
    detachGestures();
  });

  it('growth below the line moves nobody', () => {
    const { el, onResize, detachGestures } = readerRestsAt(1320);
    const lineBefore = el.blockRelTop('t2', READ_BLOCK);

    el.setBlockHeight('t2', 3, 900);
    el.setTurnHeightOf('t5', 2000);
    onResize();

    expect(el.scrollTop).toBe(1320);
    expect(el.blockRelTop('t2', READ_BLOCK)).toBe(lineBefore);
    detachGestures();
  });

  const GAP_BELOW_ROWS = 20;
  const ROWS_HEIGHT = T2_BLOCKS.reduce((total, px) => total + px, 0);

  function readerInTheGapUnderT2() {
    const el = mockTranscript({ ids: IDS, turnHeight: 400, blocks: { t2: [...T2_BLOCKS] } });
    el.setTurnHeightOf('t2', ROWS_HEIGHT + GAP_BELOW_ROWS);
    const scroller = el as unknown as HTMLElement;
    const observers = makeScrollObservers(scroller);
    const top = 2 * 400 + ROWS_HEIGHT + GAP_BELOW_ROWS / 2;
    readerGestureForTest(scroller);
    el.scrollTop = top;
    observers.onScroll();
    readerGestureForTest(null, false);
    const growRowsAbove = () => {
      el.setBlockHeight('t2', 0, T2_BLOCKS[0] + IMAGE_GROWTH);
      el.setTurnHeightOf('t2', ROWS_HEIGHT + GAP_BELOW_ROWS + IMAGE_GROWTH);
    };
    return { el, scroller, top, growRowsAbove, ...observers };
  }

  it('keeps the hold for older rows when the pane top sits in the gap under the last row', () => {
    const { el, scroller, top, growRowsAbove, onResize, detachGestures } = readerInTheGapUnderT2();
    growRowsAbove();
    holdAcrossRelayout(scroller, top + IMAGE_GROWTH);
    onResize();
    expect(el.scrollTop).toBe(top + IMAGE_GROWTH);
    detachGestures();
  });

  it('follows growth above the gap when nothing else holds the reader', () => {
    const { el, top, growRowsAbove, onResize, detachGestures } = readerInTheGapUnderT2();
    growRowsAbove();
    onResize();
    expect(el.scrollTop).toBe(top + IMAGE_GROWTH);
    detachGestures();
  });

  it('takes growth below the reader back out of a hold measured by total height', () => {
    const { el, scroller, top, growRowsAbove, onResize, detachGestures } = readerInTheGapUnderT2();
    const grownBelow = 300;
    growRowsAbove();
    el.setTurnHeightOf('t5', 400 + grownBelow);
    holdAcrossRelayout(scroller, top + IMAGE_GROWTH + grownBelow);
    onResize();
    expect(el.scrollTop).toBe(top + IMAGE_GROWTH);
    detachGestures();
  });

  const LAST_BLOCK = T2_BLOCKS.length - 1;

  function growLastRowAbove(el: ReturnType<typeof readerInTheGapUnderT2>['el']) {
    el.setBlockHeight('t2', LAST_BLOCK, T2_BLOCKS[LAST_BLOCK] + IMAGE_GROWTH);
    el.setTurnHeightOf('t2', ROWS_HEIGHT + GAP_BELOW_ROWS + IMAGE_GROWTH);
  }

  it('follows growth of the very block above the gap', () => {
    const { el, top, onResize, detachGestures } = readerInTheGapUnderT2();
    growLastRowAbove(el);
    onResize();
    expect(el.scrollTop).toBe(top + IMAGE_GROWTH);
    detachGestures();
  });

  it('keeps a hold for growth of the very block above the gap', () => {
    const { el, scroller, top, onResize, detachGestures } = readerInTheGapUnderT2();
    growLastRowAbove(el);
    holdAcrossRelayout(scroller, top + IMAGE_GROWTH);
    onResize();
    expect(el.scrollTop).toBe(top + IMAGE_GROWTH);
    detachGestures();
  });

  it('stays put when the block across the pane top grows at its end', () => {
    const { el, onResize, detachGestures } = readerRestsAt(1320);
    el.setBlockHeight('t2', READ_BLOCK, T2_BLOCKS[READ_BLOCK] + IMAGE_GROWTH);
    onResize();
    expect(el.scrollTop).toBe(1320);
    detachGestures();
  });
});
