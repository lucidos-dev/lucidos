// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { useRef } from 'preact/hooks';
import { APP_PANEL_BARS_AWAY_ATTR, PROMPT_AWAY_ATTR, useHideOnScroll } from '../useHideOnScroll';
import { APP_SCROLL_MESSAGE_TYPE, APP_TOUCH_MESSAGE_TYPE } from '@lucidos/app-scroll';
import { focusedThreadId, mobileView, preferences } from '../../store/store';
import { viewportIsMobile } from '../../utils/viewport';
import { findSurface } from '../../store/actions/find-bar';
import { notePressOwesClick } from '../../utils/pointerPress';

const HEADER_PX = 100;
let headerPx = HEADER_PX;
const TITLE_PX = 36;
const PROMPT_PX = 92;
let promptPx = PROMPT_PX;

function Header() {
  const ref = useRef<HTMLElement>(null);
  useHideOnScroll(ref);
  return <header class="app-header" ref={ref} />;
}

function mountMobileTree(): HTMLElement {
  const wrapper = document.createElement('div');
  wrapper.className = 'mobile-swipe-wrapper';
  wrapper.innerHTML = `
    <div class="mobile-swipe-pane">
      <div class="thread-pane"><div class="thread-pane-body">
        <div class="thread-content-wrap">
          <div class="thread-content visible"><div class="mobile-thread-title-row"></div></div>
          <button class="scroll-to-top"></button>
          <button class="scroll-to-bottom"></button>
        </div>
        <div class="prompt-area"><textarea></textarea></div>
      </div></div>
    </div>`;
  document.body.appendChild(wrapper);
  return wrapper;
}

async function frames(n = 3): Promise<void> {
  for (let i = 0; i < n; i++) await new Promise((r) => setTimeout(r, 60));
}

let host: HTMLElement;
const desktopWidth = window.innerWidth;

beforeEach(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
    const height = this.classList.contains('app-header') ? headerPx
      : this.classList.contains('mobile-thread-title-row') ? TITLE_PX
        : this.classList.contains('prompt-area') ? promptPx : 0;
    return { top: 0, left: 0, right: 0, bottom: height, width: 0, height, x: 0, y: 0, toJSON() {} } as DOMRect;
  });
  headerPx = HEADER_PX;
  promptPx = PROMPT_PX;
  Object.defineProperty(window, 'innerWidth', { value: 390, configurable: true });
  preferences.value = { status: 'loaded', data: { mobile_dynamic_bars: 'true' } };
  mobileView.value = 'thread';
  viewportIsMobile.value = true;
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  findSurface.value = null;
  focusedThreadId.value = null;
  document.body.innerHTML = '';
  document.documentElement.style.fontSize = '';
  Object.defineProperty(window, 'innerWidth', { value: desktopWidth, configurable: true });
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('the bars hook across a layout swap', () => {
  it('sends the title bar away for the keyboard, with no swap', async () => {
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();
    tree.querySelector('textarea')!.focus();
    await frames();
    const title = tree.querySelector<HTMLElement>('.mobile-thread-title-row')!;
    expect(parseFloat(title.style.getPropertyValue('--mobile-header-offset'))).toBeLessThan(0);
  });

  it('binds the mobile tree that comes back, not the one the swap destroyed', async () => {
    mountMobileTree();
    render(<Header />, host);
    await frames();

    viewportIsMobile.value = false;
    document.querySelector('.mobile-swipe-wrapper')!.remove();
    await frames();
    expect(document.documentElement.hasAttribute('data-mobile-dynamic-bars')).toBe(false);
    expect(document.documentElement.style.getPropertyValue('--mobile-header-height')).toBe('');
    viewportIsMobile.value = true;
    const fresh = mountMobileTree();
    await frames();

    fresh.querySelector('textarea')!.focus();
    await frames();

    const title = fresh.querySelector<HTMLElement>('.mobile-thread-title-row')!;
    expect(parseFloat(title.style.getPropertyValue('--mobile-header-offset'))).toBeLessThan(0);
    expect(document.documentElement.style.getPropertyValue('--mobile-prompt-height')).toBe(`${PROMPT_PX / 16}rem`);
  });
});

describe('a UI scale applied after mount', () => {
  it('publishes the prompt height in the new rem', async () => {
    const observed = new Map<Element, () => void>();
    vi.stubGlobal('ResizeObserver', class {
      constructor(private cb: () => void) {}
      observe(el: Element) { observed.set(el, this.cb); }
      unobserve() {}
      disconnect() {}
    });
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();

    document.documentElement.style.fontSize = '18px';
    observed.get(tree.querySelector('.prompt-area')!)!();

    expect(document.documentElement.style.getPropertyValue('--mobile-prompt-height')).toBe(`${PROMPT_PX / 18}rem`);
  });
});

describe('a UI scale that lands before the prompt observer has run', () => {
  it('never publishes a prompt height the prompt no longer has', async () => {
    const observed = new Map<Element, () => void>();
    vi.stubGlobal('ResizeObserver', class {
      constructor(private cb: () => void) {}
      observe(el: Element) { observed.set(el, this.cb); }
      unobserve() {}
      disconnect() {}
    });
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();

    promptPx = 60;
    document.documentElement.style.fontSize = '18px';
    observed.get(tree.querySelector('.mobile-thread-title-row')!)!();

    expect(document.documentElement.style.getPropertyValue('--mobile-prompt-height')).toBe(`${60 / 18}rem`);
  });
});

describe('a header that grows while away', () => {
  it('moves by its new height, so none of it peeks in', async () => {
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();
    tree.querySelector('textarea')!.focus();
    await frames();

    headerPx = 150;
    window.dispatchEvent(new Event('resize'));
    await frames();

    expect(document.querySelector<HTMLElement>('.app-header')!.style.translate).toBe(`0 ${-150 / 16}rem`);
  });
});

function mountAppPane(): { panel: HTMLElement; frame: HTMLIFrameElement; widget: HTMLIFrameElement } {
  const wrapper = document.createElement('div');
  wrapper.className = 'mobile-swipe-wrapper';
  wrapper.innerHTML = `
    <div class="mobile-swipe-pane">
      <div class="content-pane-body has-app-ui">
        <div data-role="app-ui-panel" class="app-ui-inline"><iframe data-role="app-ui-frame"></iframe></div>
      </div>
    </div>
    <div class="mobile-swipe-pane"><iframe data-role="app-ui-frame" class="widget"></iframe></div>`;
  document.body.appendChild(wrapper);
  return {
    panel: wrapper.querySelector<HTMLElement>('[data-role="app-ui-panel"]')!,
    frame: wrapper.querySelector<HTMLIFrameElement>('.app-ui-inline iframe')!,
    widget: wrapper.querySelector<HTMLIFrameElement>('iframe.widget')!,
  };
}

function reportScroll(frame: HTMLIFrameElement, delta: number, top: number) {
  window.dispatchEvent(new MessageEvent('message', {
    data: { type: APP_SCROLL_MESSAGE_TYPE, delta, top, max: 3000 },
    source: frame.contentWindow,
  }));
}

function reportTouch(frame: HTMLIFrameElement, touching: boolean) {
  window.dispatchEvent(new MessageEvent('message', {
    data: { type: APP_TOUCH_MESSAGE_TYPE, touching },
    source: frame.contentWindow,
  }));
}

describe('the bars over an app', () => {
  const headerTranslate = () => document.querySelector<HTMLElement>('.app-header')!.style.translate;

  beforeEach(() => {
    mobileView.value = 'content';
  });

  it("follow the app's reported scroll, and take the panel with them", async () => {
    const { panel, frame } = mountAppPane();
    render(<Header />, host);
    await frames();

    reportScroll(frame, 300, 300);
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(true);

    reportScroll(frame, -50, 250);
    expect(headerTranslate()).toBe('');
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(false);
  });

  it('stay shown near the top of the app', async () => {
    const { frame } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportScroll(frame, 60, 60);
    expect(headerTranslate()).toBe('');
  });

  it("ignore a widget frame's scroll", async () => {
    const { panel, widget } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportScroll(widget, 300, 300);
    expect(headerTranslate()).toBe('');
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(false);
  });

  it('stay pinned with dynamic bars off', async () => {
    preferences.value = { status: 'loaded', data: { mobile_dynamic_bars: 'false' } };
    const { panel, frame } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportScroll(frame, 300, 300);
    expect(headerTranslate()).toBe('');
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(false);
  });

  it('come back when the app reloads into a new frame', async () => {
    const { panel, frame } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportScroll(frame, 300, 300);
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(true);

    const reloaded = document.createElement('iframe');
    reloaded.setAttribute('data-role', 'app-ui-frame');
    frame.replaceWith(reloaded);
    await frames();
    expect(headerTranslate()).toBe('');
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(false);
  });

  it('hold still while the finger is on the app, and move once it lifts', async () => {
    const { panel, frame } = mountAppPane();
    render(<Header />, host);
    await frames();

    reportTouch(frame, true);
    reportScroll(frame, 300, 300);
    expect(headerTranslate()).toBe('');
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(false);
    reportTouch(frame, false);
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(true);

    reportTouch(frame, true);
    reportScroll(frame, -50, 250);
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(true);
    reportTouch(frame, false);
    expect(headerTranslate()).toBe('');
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(false);
  });

  it("ignore a widget frame's touch", async () => {
    const { panel, frame, widget } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportTouch(widget, true);
    reportScroll(frame, 300, 300);
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(true);
  });

  it('forget the finger when the app reloads into a new frame', async () => {
    const { panel, frame } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportTouch(frame, true);

    const reloaded = document.createElement('iframe');
    reloaded.setAttribute('data-role', 'app-ui-frame');
    frame.replaceWith(reloaded);
    await frames();
    reportScroll(reloaded, 300, 300);
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(true);
  });

  it('forget the finger on a pane swipe', async () => {
    mountMobileTree();
    const { panel, frame } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportTouch(frame, true);

    mobileView.value = 'thread';
    await frames();
    mobileView.value = 'content';
    await frames();
    reportScroll(frame, 300, 300);
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(true);
  });

  it('show the bars when the find bar pins them under a finger', async () => {
    const { panel, frame } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportScroll(frame, 300, 300);
    reportTouch(frame, true);

    findSurface.value = 'content';
    await frames();
    expect(headerTranslate()).toBe('');
    expect(panel.hasAttribute(APP_PANEL_BARS_AWAY_ATTR)).toBe(false);
  });

  it('write the header only when its place changes', async () => {
    const { frame } = mountAppPane();
    render(<Header />, host);
    await frames();
    reportScroll(frame, 300, 300);
    const header = document.querySelector<HTMLElement>('.app-header')!;
    let value = header.style.translate;
    let writes = 0;
    Object.defineProperty(header.style, 'translate', {
      configurable: true,
      get: () => value,
      set: (next: string) => { writes++; value = next; },
    });
    reportScroll(frame, 40, 340);
    reportScroll(frame, 40, 380);
    expect(writes).toBe(0);
    expect(value).toBe(`0 ${-HEADER_PX / 16}rem`);
  });
});

describe('keyboard close restores the mobile header and title bar', () => {
  const headerTranslate = () => document.querySelector<HTMLElement>('.app-header')!.style.translate;

  it('restores the header when the page hides while a press was still pending at blur', async () => {
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();

    const textarea = tree.querySelector<HTMLTextAreaElement>('textarea')!;
    const title = tree.querySelector<HTMLElement>('.mobile-thread-title-row')!;
    textarea.focus();
    await frames();
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);
    expect(parseFloat(title.style.getPropertyValue('--mobile-header-offset'))).toBeLessThan(0);

    notePressOwesClick();
    textarea.blur();
    await frames();
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);

    window.dispatchEvent(new Event('pagehide'));
    await frames();

    expect(headerTranslate()).toBe('');
    expect(parseFloat(title.style.getPropertyValue('--mobile-header-offset'))).toBe(0);
  });

  it('recovers stale keyboardOpen on visualViewport resize when focusout was missed', async () => {
    const vv = new EventTarget();
    vi.stubGlobal('visualViewport', vv);
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();

    const textarea = tree.querySelector<HTMLTextAreaElement>('textarea')!;
    textarea.focus();
    await frames();
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);

    textarea.remove();
    expect(document.activeElement).toBe(document.body);
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);

    vv.dispatchEvent(new Event('resize'));
    expect(headerTranslate()).toBe('');
  });

  it('holds scroll position when recovering stale keyboardOpen on a scrolled thread', async () => {
    const vv = new EventTarget();
    vi.stubGlobal('visualViewport', vv);
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();

    const scroller = tree.querySelector<HTMLElement>('.thread-content')!;
    Object.defineProperty(scroller, 'scrollHeight', { value: 2000, configurable: true });
    Object.defineProperty(scroller, 'clientHeight', { value: 600, configurable: true });
    const textarea = tree.querySelector<HTMLTextAreaElement>('textarea')!;
    textarea.focus();
    await frames();
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);

    scroller.scrollTop = 200;
    textarea.remove();
    vv.dispatchEvent(new Event('resize'));

    expect(headerTranslate()).toBe('');
    expect(scroller.scrollTop).toBe(200 + HEADER_PX);
  });

  it('recovers stale keyboardOpen on visibilitychange resume when focusout was missed', async () => {
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();

    const textarea = tree.querySelector<HTMLTextAreaElement>('textarea')!;
    textarea.focus();
    await frames();
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);

    textarea.remove();
    document.dispatchEvent(new Event('visibilitychange'));
    expect(headerTranslate()).toBe('');
  });

  it('recovers stale keyboardOpen on reveal-mobile-bars when focusout was missed', async () => {
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();

    const textarea = tree.querySelector<HTMLTextAreaElement>('textarea')!;
    textarea.focus();
    await frames();
    expect(headerTranslate()).toBe(`0 ${-HEADER_PX / 16}rem`);

    textarea.remove();
    document.dispatchEvent(new CustomEvent('reveal-mobile-bars'));
    expect(headerTranslate()).toBe('');
  });
});

describe('PROMPT_AWAY_ATTR on .prompt-area', () => {
  it('marks .prompt-area away while scrolled down and clears on reveal or unmount', async () => {
    focusedThreadId.value = 'thread-1';
    const tree = mountMobileTree();
    render(<Header />, host);
    await frames();

    const scroller = tree.querySelector<HTMLElement>('.thread-content.visible')!;
    const prompt = tree.querySelector<HTMLElement>('.prompt-area')!;
    Object.defineProperty(scroller, 'scrollHeight', { value: 2000, configurable: true });
    Object.defineProperty(scroller, 'clientHeight', { value: 600, configurable: true });

    expect(prompt.hasAttribute(PROMPT_AWAY_ATTR)).toBe(false);

    scroller.scrollTop = 200;
    scroller.dispatchEvent(new Event('scroll'));
    await frames();
    expect(prompt.hasAttribute(PROMPT_AWAY_ATTR)).toBe(true);
    expect(prompt.style.translate).toBe(`0 ${PROMPT_PX / 16}rem`);

    document.dispatchEvent(new CustomEvent('reveal-mobile-bars'));
    expect(prompt.hasAttribute(PROMPT_AWAY_ATTR)).toBe(false);
    expect(prompt.style.translate).toBe('');

    scroller.scrollTop = 400;
    scroller.dispatchEvent(new Event('scroll'));
    await frames();
    expect(prompt.hasAttribute(PROMPT_AWAY_ATTR)).toBe(true);

    render(null, host);
    expect(prompt.hasAttribute(PROMPT_AWAY_ATTR)).toBe(false);
  });
});
