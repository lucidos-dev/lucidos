import { isReducedMotion } from './motion';

interface PillRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface TrackedState {
  active: HTMLElement | null;
  rect: PillRect | null;
}

const GEOMETRY_EPSILON_PX = 0.25;
const READY_ATTR = 'data-segmented-ready';
const ANIMATED_ATTR = 'data-segmented-animated';

function sameRect(a: PillRect | null, b: PillRect): boolean {
  if (!a) return false;
  return Math.abs(a.x - b.x) < GEOMETRY_EPSILON_PX
    && Math.abs(a.y - b.y) < GEOMETRY_EPSILON_PX
    && Math.abs(a.w - b.w) < GEOMETRY_EPSILON_PX
    && Math.abs(a.h - b.h) < GEOMETRY_EPSILON_PX;
}

function findActiveSegment(control: HTMLElement): HTMLElement | null {
  for (const child of control.children) {
    if (!(child instanceof HTMLElement)) continue;
    if (
      child.classList.contains('active')
      || child.getAttribute('aria-pressed') === 'true'
      || child.getAttribute('aria-selected') === 'true'
    ) {
      return child;
    }
  }
  return null;
}

function measureSegment(control: HTMLElement, active: HTMLElement): PillRect | null {
  const cr = control.getBoundingClientRect();
  const ar = active.getBoundingClientRect();
  if (ar.width <= 0 && ar.height <= 0) return null;
  const sx = control.offsetWidth > 0 && cr.width > 0 ? cr.width / control.offsetWidth : 1;
  const sy = control.offsetHeight > 0 && cr.height > 0 ? cr.height / control.offsetHeight : 1;
  return {
    x: (ar.left - cr.left) / sx - control.clientLeft,
    y: (ar.top - cr.top) / sy - control.clientTop,
    w: ar.width / sx,
    h: ar.height / sy,
  };
}

function clearControl(control: HTMLElement, tracked: WeakMap<HTMLElement, TrackedState>): void {
  tracked.delete(control);
  control.removeAttribute(READY_ATTR);
  control.removeAttribute(ANIMATED_ATTR);
  control.style.removeProperty('--segmented-pill-x');
  control.style.removeProperty('--segmented-pill-y');
  control.style.removeProperty('--segmented-pill-w');
  control.style.removeProperty('--segmented-pill-h');
}

function syncControl(
  control: HTMLElement,
  tracked: WeakMap<HTMLElement, TrackedState>,
  allowAnimate: boolean,
): boolean {
  const active = findActiveSegment(control);
  if (!active) {
    clearControl(control, tracked);
    return false;
  }
  const rect = measureSegment(control, active);
  if (!rect) {
    clearControl(control, tracked);
    return false;
  }

  const prev = tracked.get(control);
  if (prev && prev.active === active && sameRect(prev.rect, rect)) {
    return true;
  }

  const shouldAnimate = allowAnimate
    && prev?.active != null
    && prev.active !== active
    && !isReducedMotion();

  if (shouldAnimate) {
    control.setAttribute(ANIMATED_ATTR, 'true');
  } else {
    control.removeAttribute(ANIMATED_ATTR);
  }

  control.style.setProperty('--segmented-pill-x', `${rect.x}px`);
  control.style.setProperty('--segmented-pill-y', `${rect.y}px`);
  control.style.setProperty('--segmented-pill-w', `${rect.w}px`);
  control.style.setProperty('--segmented-pill-h', `${rect.h}px`);
  control.setAttribute(READY_ATTR, 'true');
  tracked.set(control, { active, rect });
  return true;
}

function collectControls(node: Node, into: Set<HTMLElement>): void {
  if (!(node instanceof HTMLElement)) return;
  if (node.classList.contains('segmented-control')) into.add(node);
  if (node.childElementCount > 0) {
    node.querySelectorAll<HTMLElement>('.segmented-control').forEach((el) => into.add(el));
  }
}

export function installSegmentedControls(root: Document = document): () => void {
  const tracked = new WeakMap<HTMLElement, TrackedState>();
  const observed = new Set<HTMLElement>();

  const resizeObserver = typeof ResizeObserver === 'function'
    ? new ResizeObserver((entries) => {
      for (const entry of entries) {
        const el = entry.target;
        if (!(el instanceof HTMLElement)) continue;
        if (!el.isConnected) {
          untrack(el);
          continue;
        }
        syncControl(el, tracked, false);
      }
    })
    : null;

  function track(control: HTMLElement): void {
    if (!observed.has(control)) {
      observed.add(control);
      resizeObserver?.observe(control);
    }
    syncControl(control, tracked, false);
  }

  function untrack(control: HTMLElement): void {
    if (observed.delete(control)) {
      resizeObserver?.unobserve(control);
    }
    tracked.delete(control);
  }

  const mutationObserver = typeof MutationObserver === 'function' && root.documentElement
    ? new MutationObserver((records) => {
      const added = new Set<HTMLElement>();
      const removed = new Set<HTMLElement>();
      const dirty = new Set<HTMLElement>();

      for (const record of records) {
        if (record.type === 'attributes') {
          const target = record.target;
          if (!(target instanceof HTMLElement)) continue;
          if (target.classList.contains('segmented-control')) {
            dirty.add(target);
          } else if (target.parentElement?.classList.contains('segmented-control')) {
            dirty.add(target.parentElement);
          }
          continue;
        }
        if (record.target instanceof HTMLElement && record.target.classList.contains('segmented-control')) {
          dirty.add(record.target);
        }
        record.addedNodes.forEach((node) => collectControls(node, added));
        record.removedNodes.forEach((node) => collectControls(node, removed));
      }

      for (const control of removed) {
        if (!control.isConnected) untrack(control);
      }
      for (const control of added) {
        if (control.isConnected) track(control);
      }
      for (const control of dirty) {
        if (!control.isConnected) continue;
        if (!observed.has(control)) {
          observed.add(control);
          resizeObserver?.observe(control);
        }
        syncControl(control, tracked, true);
      }
    })
    : null;

  mutationObserver?.observe(root.documentElement, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ['class', 'aria-pressed', 'aria-selected'],
  });

  const onFontsLoaded = () => {
    for (const control of observed) {
      if (!control.isConnected) {
        untrack(control);
        continue;
      }
      syncControl(control, tracked, false);
    }
  };
  const fonts = root.fonts;
  fonts?.addEventListener?.('loadingdone', onFontsLoaded);

  root.querySelectorAll<HTMLElement>('.segmented-control').forEach(track);

  return () => {
    mutationObserver?.disconnect();
    resizeObserver?.disconnect();
    fonts?.removeEventListener?.('loadingdone', onFontsLoaded);
    for (const control of observed) {
      clearControl(control, tracked);
    }
    observed.clear();
  };
}
