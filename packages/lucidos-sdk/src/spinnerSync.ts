export const SYNCED_ANIMATION_NAME = 'spin';
const PHASE_TOLERANCE_MS = 1;

function syncedPeriod(animation: Animation): number | null {
  if (!('animationName' in animation) || animation.animationName !== SYNCED_ANIMATION_NAME) return null;
  if (animation.playState !== 'running') return null;
  const timing = animation.effect?.getComputedTiming();
  if (timing?.iterations !== Infinity) return null;
  const period = Number(timing.duration);
  return period > 0 ? period : null;
}

export function wallClockStartTime(period: number, timeOrigin: number): number {
  return -(timeOrigin % period);
}

export function syncSpinners(root: Element): void {
  if (typeof root.getAnimations !== 'function') return;
  for (const animation of root.getAnimations({ subtree: true })) {
    const period = syncedPeriod(animation);
    if (period === null) continue;
    const startTime = wallClockStartTime(period, performance.timeOrigin);
    if (Math.abs(Number(animation.startTime) - startTime) >= PHASE_TOLERANCE_MS) animation.startTime = startTime;
  }
}

export function installSpinnerSync(root: Document = document): () => void {
  const onSpin = (event: Event) => {
    const { animationName, target } = event as AnimationEvent;
    if (animationName !== SYNCED_ANIMATION_NAME) return;
    if (target && 'getAnimations' in target) syncSpinners(target as Element);
  };
  root.addEventListener('animationstart', onSpin, true);
  root.addEventListener('animationiteration', onSpin, true);
  return () => {
    root.removeEventListener('animationstart', onSpin, true);
    root.removeEventListener('animationiteration', onSpin, true);
  };
}
