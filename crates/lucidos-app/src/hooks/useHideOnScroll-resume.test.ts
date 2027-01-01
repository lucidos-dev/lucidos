// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { h, render } from 'preact';
import { act } from 'preact/test-utils';
import { useHideOnScroll } from './useHideOnScroll';
import { viewportIsMobile } from '../utils/viewport';
import { mobileView } from '../store/store';

describe('mobile header measurements after suspension', () => {
  let host: HTMLElement;
  const wasMobile = viewportIsMobile.peek();
  const previousView = mobileView.peek();

  afterEach(() => {
    if (host) {
      act(() => render(null, host));
      host.remove();
    }
    viewportIsMobile.value = wasMobile;
    mobileView.value = previousView;
    document.documentElement.style.removeProperty('--mobile-header-height');
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  function mountScrolledThread(): { scroller: Element; setHeaderHeight: (px: number) => void } {
    vi.useFakeTimers();
    vi.spyOn(window, 'innerWidth', 'get').mockReturnValue(375);
    viewportIsMobile.value = true;
    mobileView.value = 'thread';
    host = document.createElement('div');
    document.body.append(host);
    const header = document.createElement('header');
    let height = 100;
    vi.spyOn(header, 'getBoundingClientRect').mockImplementation(() => ({ height }) as DOMRect);
    function Harness() {
      useHideOnScroll({ current: header });
      return h('div', { class: 'mobile-swipe-pane' },
        h('div', { class: 'thread-content visible' }));
    }
    act(() => render(h(Harness, {}), host));
    act(() => { vi.advanceTimersByTime(1000); });
    const scroller = host.querySelector('.thread-content')!;
    Object.defineProperty(scroller, 'scrollHeight', { value: 2000 });
    Object.defineProperty(scroller, 'clientHeight', { value: 500 });
    scroller.scrollTop = 300;
    return { scroller, setHeaderHeight: (px) => { height = px; } };
  }

  it('holds the reader on their row when a banner grows the header', () => {
    const { scroller, setHeaderHeight } = mountScrolledThread();
    setHeaderHeight(200);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(400);
  });

  it('returns the reader to their row when a hidden header comes back', () => {
    const { scroller, setHeaderHeight } = mountScrolledThread();
    setHeaderHeight(0);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(200);
    setHeaderHeight(100);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(300);
  });

  it('returns a reader nearer the top than the header is tall to their offset', () => {
    const { scroller, setHeaderHeight } = mountScrolledThread();
    scroller.scrollTop = 40;
    setHeaderHeight(0);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(0);
    setHeaderHeight(100);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(40);
  });

  it('returns a reader exactly one header down to their offset', () => {
    const { scroller, setHeaderHeight } = mountScrolledThread();
    scroller.scrollTop = 100;
    setHeaderHeight(0);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(0);
    setHeaderHeight(100);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(100);
  });

  it('leaves a reader who scrolled back to the top there when the header returns', () => {
    const { scroller, setHeaderHeight } = mountScrolledThread();
    scroller.scrollTop = 40;
    setHeaderHeight(0);
    act(() => { window.dispatchEvent(new Event('resize')); });
    scroller.scrollTop = 200;
    scroller.dispatchEvent(new Event('scroll'));
    scroller.scrollTop = 0;
    scroller.dispatchEvent(new Event('scroll'));
    setHeaderHeight(100);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(0);
  });

  it('ignores the top hold once the reader has moved, even before their scroll event fires', () => {
    const { scroller, setHeaderHeight } = mountScrolledThread();
    scroller.scrollTop = 40;
    setHeaderHeight(0);
    act(() => { window.dispatchEvent(new Event('resize')); });
    scroller.scrollTop = 200;
    setHeaderHeight(100);
    act(() => { window.dispatchEvent(new Event('resize')); });
    expect(scroller.scrollTop).toBe(300);
  });

  it.each(['pageshow', 'visibilitychange'])('remeasures on %s while holding the reader on their row', (event) => {
    const { scroller, setHeaderHeight } = mountScrolledThread();
    const before = document.documentElement.style.getPropertyValue('--mobile-header-height');
    const height = 60;
    setHeaderHeight(height);
    act(() => {
      (event === 'pageshow' ? window : document).dispatchEvent(new Event(event));
    });
    const after = document.documentElement.style.getPropertyValue('--mobile-header-height');
    expect(after).not.toBe(before);
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
    expect(parseFloat(after) * rem).toBeCloseTo(height);
    expect(scroller.scrollTop).toBe(260);
  });
});
