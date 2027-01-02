import type { Page } from '@playwright/test';

export const TOUCH_TARGET_PX = 44;
export const TOUCH_ROW_PX = 32;

export const FULL_WIDTH_ROWS = '.dropdown-option, .folder-header, .file-item, .file-search-result, .thread-filter-option, '
  + '.form-checkbox-row, .file-preview-path-folder, .ws-picker-menu-item, input:not([type="hidden"], [type="checkbox"], [type="radio"]), .dropdown-chevron';

export const SMALL_ON_PURPOSE: ReadonlyArray<{ selector: string; reason: string }> = [
  {
    selector: 'p a, li a, .markdown a, '
      + '.accent-link:not(:is(.list-row-name, .settings-row, .backup-folder-link-row) > *, .system-api-url)',
    reason: 'a link inside a sentence',
  },
  { selector: '.mobile-dot', reason: 'the pane dots, which a swipe replaces' },
  {
    selector: '.step-main, .step-context, .event-row-fold-toggle:not(.change-row-commits *), .initiator-timestamp-button, .response-executor, .event-name-link',
    reason: 'a text toggle inside a transcript line, where 44 px would space out the conversation',
  },
  { selector: '.line-number', reason: 'a line of code, where 44 px would space out the file' },
  { selector: '.memory-importance-segment', reason: 'a chart part, as wide as its share' },
  { selector: '.turn-controls .icon-btn', reason: 'capped on every side, so it leaves the turn header its taps' },
  {
    selector: '.response-message-controls .icon-btn',
    reason: 'capped above and below, so the text and the message above keep their taps',
  },
  { selector: '.toast-actions .action-btn', reason: 'capped above and below, so stacked toasts keep their taps' },
];

export interface TouchFault {
  control: string;
  fault: string;
}

export interface TouchReport {
  measured: number;
  faults: TouchFault[];
}

export async function probeTouchAreas(page: Page, root = 'body'): Promise<TouchReport> {
  return page.evaluate(async ({ root, target, rowTarget, rows, skip }) => {
    const CONTROLS = 'button, a[href], summary, label.toggle-switch, [role="button"], [role="switch"], '
      + `[role="tab"], [role="checkbox"], [role="option"], [role^="menuitem"], .drawer-item, ${rows}`;
    const SOLID_EDGES = '.app-header, .mobile-thread-title-row, .edge-swipe-zone, .prompt-box';
    const MIDPOINT_SLACK = 3;
    const TOLERANCE = 1.5;
    const PIXEL_SNAP = 0.5;
    const verdicts = new Map<Element, string>();
    const names = new Map<Element, string>();

    const nameOf = (e: Element) => `${e.tagName.toLowerCase()}.${(e.getAttribute('class') ?? '').trim().split(/\s+/).join('.')}`
      + ` "${(e.getAttribute('aria-label') ?? e.textContent ?? '').trim().slice(0, 30)}"`;

    const scrollportOf = (e: Element, axis: 'x' | 'y') => {
      let lo = 0;
      let hi = axis === 'x' ? innerWidth : innerHeight;
      for (let p = e.parentElement; p; p = p.parentElement) {
        const cs = getComputedStyle(p);
        const scrolls = axis === 'x'
          ? /auto|scroll|hidden|clip/.test(cs.overflowX) && p.scrollWidth > p.clientWidth + 1
          : /auto|scroll|hidden|clip/.test(cs.overflowY) && p.scrollHeight > p.clientHeight + 1;
        if (!scrolls) continue;
        const b = p.getBoundingClientRect();
        lo = Math.max(lo, axis === 'x' ? b.left : b.top);
        hi = Math.min(hi, axis === 'x' ? b.right : b.bottom);
      }
      return { lo, hi };
    };

    const disabledAt = (x: number, y: number) => Array.from(document.querySelectorAll(':disabled')).find((e) => {
      const b = e.getBoundingClientRect();
      return b.left <= x && x <= b.right && b.top <= y && y <= b.bottom;
    });

    const judge = (e: Element): string | null => {
      const r = e.getBoundingClientRect();
      const cx = r.left + r.width / 2;
      const cy = r.top + r.height / 2;
      const at = (x: number, y: number) => document.elementFromPoint(x, y);
      const mine = (x: number, y: number) => {
        const hit = at(x, y);
        return !!hit && (e === hit || e.contains(hit));
      };
      if (!mine(cx, cy)) return null;

      const edges: Array<[number, number]> = [
        [cx, r.top + 2], [cx, r.bottom - 2], [r.left + 3, cy], [r.right - 3, cy],
      ];
      for (const [x, y] of edges) {
        const other = at(x, y)?.closest(CONTROLS);
        if (!other || other === e || other.contains(e) || e.contains(other)) continue;
        const o = other.getBoundingClientRect();
        if (e.matches('input') && o.left >= r.left && o.right <= r.right && o.top >= r.top && o.bottom <= r.bottom) continue;
        const drawnOnTop = o.left - PIXEL_SNAP <= x && x <= o.right + PIXEL_SNAP
          && o.top - PIXEL_SNAP <= y && y <= o.bottom + PIXEL_SNAP;
        if (!drawnOnTop) return `its drawn edge at ${Math.round(x)},${Math.round(y)} taps ${nameOf(other)}`;
      }
      if (skip && e.matches(skip)) return '';

      for (const [axis, dx, dy, half] of [['x', 1, 0, r.width / 2], ['y', 0, 1, r.height / 2]] as const) {
        const need = axis === 'y' && e.matches(rows) ? rowTarget : target;
        const reach = (sign: 1 | -1) => {
          let d = 0;
          while (d < need / 2 && mine(cx + sign * dx * (d + 0.5), cy + sign * dy * (d + 0.5))) d += 0.5;
          return d;
        };
        const reaches = { [-1]: reach(-1), 1: reach(1) };
        if (reaches[-1] + reaches[1] >= need - TOLERANCE) continue;
        const port = scrollportOf(e, axis);
        const centre = axis === 'x' ? cx : cy;
        for (const sign of [-1, 1] as const) {
          const d = reaches[sign];
          if (d >= need / 2 - TOLERANCE) continue;
          const stop = centre + sign * (d + TOLERANCE);
          if (stop <= port.lo + TOLERANCE || stop >= port.hi - TOLERANCE) continue;
          const beside = (k: number) => at(cx + sign * dx * k, cy + sign * dy * k);
          const beyond = beside(d + 2);
          const wall = beyond?.closest(SOLID_EDGES);
          if (wall && !wall.contains(e)) continue;
          let neighbour: Element | null = null;
          for (let k = d + 2; !neighbour && k <= Math.max(d + 2, need - half); k++) {
            const control = disabledAt(cx + sign * dx * k, cy + sign * dy * k) ?? beside(k)?.closest(CONTROLS);
            if (control && control !== e && !e.contains(control)) neighbour = control;
          }
          if (neighbour) {
            if (neighbour.contains(e)) continue;
            const n = neighbour.getBoundingClientRect();
            const near = axis === 'x'
              ? (sign > 0 ? n.left - r.right : r.left - n.right)
              : (sign > 0 ? n.top - r.bottom : r.top - n.bottom);
            if (near < 0 || d - half >= near / 2 - MIDPOINT_SLACK) continue;
          }
          const side = axis === 'x' ? (sign > 0 ? 'right' : 'left') : (sign > 0 ? 'below' : 'above');
          return `takes ${reaches[-1] + reaches[1]} px on ${axis}, with free room ${side} at ${beyond ? nameOf(beyond) : 'nothing'}`;
        }
      }
      return '';
    };

    const pointer = (e: Element) => getComputedStyle(e).cursor === 'pointer';
    const tappable = () => Array.from(document.querySelectorAll(`${root} *`)).filter((e) =>
      e.matches(CONTROLS) || (pointer(e) && !!e.parentElement && !pointer(e.parentElement) && !e.matches('input, label')));

    const scan = () => {
      for (const e of tappable()) {
        if (verdicts.get(e) === '') continue;
        const r = e.getBoundingClientRect();
        if (!r.width || !r.height || r.left < 0 || r.right > innerWidth + 1) continue;
        const verdict = judge(e);
        if (verdict === null) continue;
        verdicts.set(e, verdict);
        names.set(e, nameOf(e));
      }
    };

    const frame = () => new Promise((done) => requestAnimationFrame(() => done(null)));
    scan();
    const scrollers = Array.from(document.querySelectorAll(`${root}, ${root} *`)).filter((e) => {
      const b = e.getBoundingClientRect();
      return b.left >= 0 && b.right <= innerWidth + 1 && e.clientHeight > 200
        && e.scrollHeight > e.clientHeight + 20 && /auto|scroll/.test(getComputedStyle(e).overflowY);
    });
    for (const scroller of scrollers) {
      const step = Math.max(100, scroller.clientHeight / 2);
      for (let y = 0; y < scroller.scrollHeight; y += step) {
        scroller.scrollTop = y;
        await frame();
        await frame();
        scan();
      }
      scroller.scrollTop = 0;
      await frame();
    }

    return {
      measured: verdicts.size,
      faults: [...verdicts].filter(([, v]) => v !== '').map(([e, fault]) => ({ control: names.get(e)!, fault })),
    };
  }, { root, target: TOUCH_TARGET_PX, rowTarget: TOUCH_ROW_PX, rows: FULL_WIDTH_ROWS, skip: SMALL_ON_PURPOSE.map(s => s.selector).join(', ') });
}
