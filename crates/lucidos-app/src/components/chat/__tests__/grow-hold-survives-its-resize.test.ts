import { describe, it, expect, beforeEach, afterEach } from 'vitest';

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as any).HTMLElement = class HTMLElement {};
}
if (typeof globalThis.requestAnimationFrame === 'undefined') {
  (globalThis as any).requestAnimationFrame = (cb: any) => { cb(0); return 0; };
  (globalThis as any).cancelAnimationFrame = () => {};
}

import { mockTranscript } from './scroll-test-helpers';
import {
  clearPendingEventScroll,
  holdAcrossRelayout,
  holdGrowthAbove,
  makeScrollObservers,
  readerGestureForTest,
  setFollowLiveEdge,
} from '../scrollState';

const IDS = ['t0', 't1', 't2', 't3', 't4', 't5'];
const ROWS = 20;
const TURN_PX = 400;
const ROW_PX = TURN_PX / ROWS;
const HIDDEN_ROWS = 10;
const GROWN_PX = HIDDEN_ROWS * ROW_PX;

describe('a grow hold above the reader', () => {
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

  function readerInsideAClampedTurn() {
    const el = mockTranscript({ ids: IDS, turnHeight: TURN_PX, rowsPerTurn: ROWS });
    el.setRowsHidden('t2', HIDDEN_ROWS);
    const scroller = el as unknown as HTMLElement;
    const observers = makeScrollObservers(scroller);
    readerGestureForTest(scroller);
    el.scrollTop = 900;
    observers.onScroll();
    readerGestureForTest(null, false);
    return { el, scroller, ...observers };
  }

  it('survives the resize when the reading line has no row to stand on', () => {
    const { el, scroller, onScroll, onResize, detachGestures } = readerInsideAClampedTurn();
    const prevTop = el.scrollTop;
    const prevHeight = el.scrollHeight;

    el.setRowsHidden('t2', 0);
    holdGrowthAbove(scroller, prevTop, prevHeight);
    onScroll();
    onResize();

    expect(el.scrollTop).toBe(prevTop + GROWN_PX);
    detachGestures();
  });

  it('keeps a reader on a prompt whose response grows below it', () => {
    const el = mockTranscript({ ids: IDS, turnHeight: TURN_PX, blocks: { t2: [TURN_PX / 2, TURN_PX / 2] } });
    const scroller = el as unknown as HTMLElement;
    const { onScroll, onResize, detachGestures } = makeScrollObservers(scroller);
    readerGestureForTest(scroller);
    el.scrollTop = 900;
    onScroll();
    readerGestureForTest(null, false);
    const prevTop = el.scrollTop;
    const prevHeight = el.scrollHeight;

    el.setBlockHeight('t2', 1, TURN_PX / 2 + GROWN_PX);
    holdGrowthAbove(scroller, prevTop, prevHeight);
    onScroll();
    onResize();

    expect(el.scrollTop).toBe(prevTop);
    detachGestures();
  });

  it('does not count growth below the reader as growth above', () => {
    const el = mockTranscript({ ids: IDS, turnHeight: TURN_PX });
    const scroller = el as unknown as HTMLElement;
    const { onScroll, onResize, detachGestures } = makeScrollObservers(scroller);
    readerGestureForTest(scroller);
    el.scrollTop = 900;
    onScroll();
    readerGestureForTest(null, false);
    const prevTop = el.scrollTop;
    const prevHeight = el.scrollHeight;

    el.setTurnHeightOf('t0', TURN_PX + GROWN_PX);
    el.setTurnHeightOf('t5', TURN_PX + 300);
    holdGrowthAbove(scroller, prevTop, prevHeight);
    onScroll();
    onResize();

    expect(el.scrollTop).toBe(prevTop + GROWN_PX);
    detachGestures();
  });

  it('leaves a plain hold open to correction by the reading line', () => {
    const { el, scroller, onScroll, onResize, detachGestures } = readerInsideAClampedTurn();
    const prevTop = el.scrollTop;

    el.setRowsHidden('t2', 0);
    holdAcrossRelayout(scroller, prevTop + GROWN_PX);
    onScroll();
    onResize();

    expect(el.scrollTop).toBe(prevTop);
    detachGestures();
  });
});
