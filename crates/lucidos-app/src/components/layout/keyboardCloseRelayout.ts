const RESTORED_SLACK_PX = 4;

const KEYBOARD_COVER_MIN_PX = 100;

export interface ViewportSample {
  height: number;
  layoutViewport: number;
}

export type CoverWatch = number | null;

export function foldViewportReading(
  watch: CoverWatch,
  sample: ViewportSample,
): { watch: CoverWatch; closed: boolean; covered: boolean } {
  const full = sample.layoutViewport;
  if (!Number.isFinite(full) || full <= 0 || !Number.isFinite(sample.height) || sample.height <= 0) {
    return { watch, closed: false, covered: false };
  }
  const live = watch === full ? watch : null;
  if (sample.height <= full - KEYBOARD_COVER_MIN_PX) {
    return { watch: full, closed: false, covered: true };
  }
  if (sample.height < full - RESTORED_SLACK_PX) {
    return { watch: live, closed: false, covered: false };
  }
  return { watch: null, closed: live !== null, covered: false };
}

export function bounceHeight(current: number, layoutViewport: number): number {
  const keyboard = Math.round(layoutViewport - current);
  const span = keyboard > 0 ? keyboard : 1;
  return Math.max(1, Math.round(current - span));
}

export function relayoutShell(): boolean {
  const root = document.documentElement;
  const prior = root.style.getPropertyValue('--app-height');
  if (!/^-?[\d.]+px$/.test(prior.trim())) return false;
  const px = Number.parseFloat(prior);
  if (!Number.isFinite(px)) return false;
  const inner = window.innerHeight;
  const away = Number.isFinite(inner) && inner > 0 ? bounceHeight(px, inner) : Math.max(1, px - 1);
  root.style.setProperty('--app-height', `${away}px`);
  void root.offsetHeight;
  root.style.setProperty('--app-height', prior);
  void root.offsetHeight;
  if (typeof window.scrollTo === 'function') window.scrollTo(0, window.scrollY);
  return true;
}
