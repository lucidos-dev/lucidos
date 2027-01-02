// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { RungPicker } from '../RungPicker';

let host: HTMLDivElement;
let scrolls: { row: string | null; block: ScrollLogicalPosition | undefined }[];

beforeEach(() => {
  scrolls = [];
  vi.spyOn(Element.prototype, 'scrollIntoView').mockImplementation(function (this: Element, arg?: boolean | ScrollIntoViewOptions) {
    const block = typeof arg === 'object' ? arg.block : undefined;
    scrolls.push({ row: this.textContent, block });
  });
  host = document.createElement('div');
  host.className = 'control-dropdown';
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.restoreAllMocks();
});

const rows = ['low', 'medium', 'high', 'xhigh', 'max'].map((effort) => ({
  value: effort,
  label: `Opus 5.5 · ${effort}`,
}));

const ROW_HEIGHT = 20;
const PANEL_HEIGHT = 60;

function stubScrollerGeometry(getHeight: () => number) {
  const prevProto = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientHeight');
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, get: getHeight });
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(ROW_HEIGHT);
  vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
    if (this.classList.contains('control-list-items')) {
      const h = getHeight();
      return { top: 0, bottom: h, left: 0, right: 0, width: 0, height: h, x: 0, y: 0, toJSON: () => ({}) };
    }
    const index = rows.findIndex((r) => this.textContent?.includes(r.label));
    const scroller = this.closest?.('.control-list-items');
    const top = index < 0 ? 0 : index * ROW_HEIGHT - (scroller?.scrollTop ?? 0);
    return { top, bottom: top + ROW_HEIGHT, left: 0, right: 0, width: 0, height: ROW_HEIGHT, x: 0, y: top, toJSON: () => ({}) };
  });
  return () => {
    if (prevProto) Object.defineProperty(HTMLElement.prototype, 'clientHeight', prevProto);
    else delete (HTMLElement.prototype as { clientHeight?: number }).clientHeight;
  };
}

describe('the rung list', () => {
  it('opens with the rung in force centred in the scrollable items container, then nudges it on an arrow key', () => {
    const restore = stubScrollerGeometry(() => PANEL_HEIGHT);
    try {
      act(() => {
        render(<RungPicker label="Model" rows={rows} current="high" onPick={() => {}} />, host);
      });
      const scroller = host.querySelector<HTMLElement>('.control-list-items')!;
      expect(scroller).not.toBeNull();
      expect(scroller.scrollTop).toBe(2 * ROW_HEIGHT - (PANEL_HEIGHT - ROW_HEIGHT) / 2);
      expect(host.scrollTop).toBe(0);
      expect(scrolls).toEqual([]);

      const list = host.querySelector<HTMLElement>('.control-list')!;
      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      });
      expect(scrolls[scrolls.length - 1]).toEqual({ row: expect.stringContaining('Opus 5.5 · xhigh'), block: 'nearest' });
    } finally {
      restore();
    }
  });

  it('keeps the filter input outside the scrollable items container so focusing it cannot scroll the list', () => {
    const holder = document.createElement('textarea');
    document.body.appendChild(holder);
    try {
      act(() => {
        render(<RungPicker label="Model" rows={rows} current="high" keyboardHolder={holder} onPick={() => {}} />, host);
      });
      const filterInput = host.querySelector<HTMLInputElement>('.control-filter');
      const scroller = host.querySelector<HTMLElement>('.control-list-items');
      expect(filterInput).not.toBeNull();
      expect(scroller).not.toBeNull();
      expect(scroller!.contains(filterInput)).toBe(false);
    } finally {
      holder.remove();
    }
  });

  it('re-centres on the next animation frame after layout settles', () => {
    const rafs: FrameRequestCallback[] = [];
    vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => {
      rafs.push(cb);
      return rafs.length;
    });
    let panelHeight = 0;
    const restore = stubScrollerGeometry(() => panelHeight);
    try {
      act(() => {
        render(<RungPicker label="Model" rows={rows} current="high" onPick={() => {}} />, host);
      });
      const scroller = host.querySelector<HTMLElement>('.control-list-items')!;
      panelHeight = PANEL_HEIGHT;
      scroller.scrollTop = 0;
      act(() => {
        for (const cb of rafs.splice(0)) cb(16);
      });
      expect(scroller.scrollTop).toBe(2 * ROW_HEIGHT - (PANEL_HEIGHT - ROW_HEIGHT) / 2);
    } finally {
      restore();
    }
  });

  it('syncs and centres when the current rung arrives after mount', () => {
    const restore = stubScrollerGeometry(() => PANEL_HEIGHT);
    try {
      act(() => {
        render(<RungPicker label="Model" rows={[]} current="" onPick={() => {}} />, host);
      });
      act(() => {
        render(<RungPicker label="Model" rows={rows} current="high" onPick={() => {}} />, host);
      });
      const scroller = host.querySelector<HTMLElement>('.control-list-items')!;
      expect(scroller.scrollTop).toBe(2 * ROW_HEIGHT - (PANEL_HEIGHT - ROW_HEIGHT) / 2);
      expect(host.querySelector('.control-item-active')?.textContent).toContain('Opus 5.5 · high');
    } finally {
      restore();
    }
  });

  it('re-syncs highlight and scroll when the full ladder replaces a provisional current rung', () => {
    const restore = stubScrollerGeometry(() => PANEL_HEIGHT);
    const provisional = [rows[2]];
    try {
      act(() => {
        render(<RungPicker label="Model" rows={provisional} current="high" onPick={() => {}} />, host);
      });
      expect(host.querySelector('.control-item-active')?.textContent).toContain('Opus 5.5 · high');

      act(() => {
        render(<RungPicker label="Model" rows={rows} current="high" onPick={() => {}} />, host);
      });
      const scroller = host.querySelector<HTMLElement>('.control-list-items')!;
      expect(host.querySelector('.control-item-active')?.textContent).toContain('Opus 5.5 · high');
      expect(scroller.scrollTop).toBe(2 * ROW_HEIGHT - (PANEL_HEIGHT - ROW_HEIGHT) / 2);
    } finally {
      restore();
    }
  });

  it('does not override highlight when rows update after the user navigates', () => {
    const restore = stubScrollerGeometry(() => PANEL_HEIGHT);
    try {
      act(() => {
        render(<RungPicker label="Model" rows={rows.slice(0, 4)} current="high" onPick={() => {}} />, host);
      });
      const list = host.querySelector<HTMLElement>('.control-list')!;
      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }));
      });
      expect(host.querySelector('.control-item-active')?.textContent).toContain('Opus 5.5 · medium');

      act(() => {
        render(<RungPicker label="Model" rows={rows} current="high" onPick={() => {}} />, host);
      });
      expect(host.querySelector('.control-item-active')?.textContent).toContain('Opus 5.5 · medium');
    } finally {
      restore();
    }
  });

  it('keeps the highlighted option by value when full ladder rows shift its index after navigation', () => {
    const restore = stubScrollerGeometry(() => PANEL_HEIGHT);
    const linkRow = { value: '__edit_ladder__', label: 'Edit the intelligence ladder' };
    const provisional = [rows[2], linkRow];
    const full = [...rows, linkRow];
    const onPick = vi.fn();
    try {
      act(() => {
        render(<RungPicker label="Model" rows={provisional} current="high" onPick={onPick} />, host);
      });
      const list = host.querySelector<HTMLElement>('.control-list')!;
      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      });
      expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('__edit_ladder__');

      act(() => {
        render(<RungPicker label="Model" rows={full} current="high" onPick={onPick} />, host);
      });
      expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('__edit_ladder__');

      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      });
      expect(onPick).toHaveBeenCalledWith('__edit_ladder__');
    } finally {
      restore();
    }
  });

  it('renders header content inside the scrollable items container in both the rung list and provider step', () => {
    act(() => {
      render(
        <RungPicker
          label="Model"
          rows={rows}
          current="high"
          header={<div class="rung-turn-summary">Running: Opus</div>}
          providerStep={(value) => value === 'high' ? {
            label: 'Opus 5.5 · Provider',
            options: [{ value: 'anthropic', label: 'Anthropic' }, { value: 'vertex', label: 'Vertex' }],
            current: 'anthropic',
          } : null}
          onPick={() => {}}
        />,
        host,
      );
    });
    const scroller = host.querySelector<HTMLElement>('.control-list-items')!;
    const summary = host.querySelector<HTMLElement>('.rung-turn-summary')!;
    expect(scroller.contains(summary)).toBe(true);

    const highBtn = host.querySelector<HTMLButtonElement>('button[data-value="high"]')!;
    act(() => {
      highBtn.click();
    });
    const stepScroller = host.querySelector<HTMLElement>('.control-list-items')!;
    const stepSummary = host.querySelector<HTMLElement>('.rung-turn-summary')!;
    expect(stepScroller.contains(stepSummary)).toBe(true);
  });

  it('moves highlight with PageDown, PageUp, Home, and End so Enter targets the visible option', () => {
    const restore = stubScrollerGeometry(() => PANEL_HEIGHT);
    const onPick = vi.fn();
    try {
      act(() => {
        render(<RungPicker label="Model" rows={rows} current="high" onPick={onPick} />, host);
      });
      const list = host.querySelector<HTMLElement>('.control-list')!;
      const scroller = host.querySelector<HTMLElement>('.control-list-items')!;
      const scrollTo = vi.fn();
      scroller.scrollTo = scrollTo;

      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageDown', bubbles: true, cancelable: true }));
      });
      expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('max');

      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageUp', bubbles: true, cancelable: true }));
      });
      expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('medium');

      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true, cancelable: true }));
      });
      expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('low');
      expect(scrollTo).toHaveBeenCalledWith({ top: 0 });

      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageDown', bubbles: true, cancelable: true }));
      });
      expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('xhigh');

      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true, cancelable: true }));
      });
      expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('max');
      expect(scrollTo).toHaveBeenCalledWith({ top: scroller.scrollHeight });

      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      });
      expect(onPick).toHaveBeenCalledWith('max');
    } finally {
      restore();
    }
  });

  it('updates highlight on Home and picks the first rung after a provisional ladder expands', () => {
    const onPick = vi.fn();
    act(() => {
      render(<RungPicker label="Model" rows={[rows[2]]} current="high" onPick={onPick} />, host);
    });
    expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('high');

    act(() => {
      render(<RungPicker label="Model" rows={rows} current="high" onPick={onPick} />, host);
    });
    expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('high');

    const list = host.querySelector<HTMLElement>('.control-list')!;
    act(() => {
      list.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true, cancelable: true }));
    });
    expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('low');

    act(() => {
      list.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    });
    expect(onPick).toHaveBeenCalledWith('low');
  });

  it('restores the opened rung highlight if its provider step disappears', () => {
    const onPick = vi.fn();
    const withProvider = (value: string) => value === 'high' ? {
      label: 'Provider',
      options: [
        { value: 'anthropic', label: 'Anthropic' },
        { value: 'vertex', label: 'Vertex' },
      ],
      current: 'anthropic',
    } : null;

    act(() => {
      render(<RungPicker label="Model" rows={rows} current="high" providerStep={withProvider} onPick={onPick} />, host);
    });
    const list = host.querySelector<HTMLElement>('.control-list')!;
    act(() => {
      list.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    });
    expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('anthropic');

    act(() => {
      render(<RungPicker label="Model" rows={rows} current="high" providerStep={() => null} onPick={onPick} />, host);
    });
    expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('high');

    const restoredList = host.querySelector<HTMLElement>('.control-list')!;
    act(() => {
      restoredList.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    });
    expect(onPick).toHaveBeenCalledWith('high');
  });

  it('does not skip tall wrapped rows on PageDown', () => {
    const origRect = HTMLElement.prototype.getBoundingClientRect;
    const origClientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientHeight');
    const origOffsetHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
    const heights = [40, 90, 90, 40];
    const tops = [0, 40, 130, 220];
    HTMLElement.prototype.getBoundingClientRect = function () {
      if (this.classList.contains('control-list-items')) {
        return { top: 0, bottom: 100, height: 100, left: 0, right: 200, width: 200, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
      }
      const scroller = this.closest?.('.control-list-items');
      if (scroller && this.classList.contains('control-option')) {
        const idx = Array.from(scroller.querySelectorAll('.control-option')).indexOf(this);
        const top = tops[idx] ?? 0;
        const height = heights[idx] ?? 40;
        return { top, bottom: top + height, height, left: 0, right: 200, width: 200, x: 0, y: top, toJSON: () => ({}) } as DOMRect;
      }
      return origRect.call(this);
    };
    Object.defineProperty(HTMLElement.prototype, 'clientHeight', {
      configurable: true,
      get() { return this.classList.contains('control-list-items') ? 100 : 0; },
    });
    Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
      configurable: true,
      get() {
        const scroller = this.closest?.('.control-list-items');
        if (scroller && this.classList.contains('control-option')) {
          const idx = Array.from(scroller.querySelectorAll('.control-option')).indexOf(this);
          return heights[idx] ?? 40;
        }
        return 0;
      },
    });
    try {
      act(() => {
        render(<RungPicker label="Model" rows={rows} current="low" onPick={() => {}} />, host);
      });
      const list = host.querySelector<HTMLElement>('.control-list')!;
      act(() => {
        list.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageDown', bubbles: true, cancelable: true }));
      });
      expect(host.querySelector('.control-item-active')?.getAttribute('data-value')).toBe('medium');
    } finally {
      HTMLElement.prototype.getBoundingClientRect = origRect;
      if (origClientHeight) Object.defineProperty(HTMLElement.prototype, 'clientHeight', origClientHeight);
      if (origOffsetHeight) Object.defineProperty(HTMLElement.prototype, 'offsetHeight', origOffsetHeight);
    }
  });
});
