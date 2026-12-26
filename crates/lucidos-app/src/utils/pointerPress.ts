
let pressed = false;

function isPrimaryPress(e: Event): boolean {
  return e.isTrusted && (e as PointerEvent).isPrimary !== false;
}

function isFinalTouchEnd(e: Event): boolean {
  return e.isTrusted && ((e as TouchEvent).touches?.length ?? 0) === 0;
}

if (typeof document !== 'undefined') {
  document.addEventListener('pointerdown', (e) => {
    if (isPrimaryPress(e) && (e as PointerEvent).button === 0) pressed = true;
  }, true);
  const release = (e: Event) => { if (isPrimaryPress(e)) pressed = false; };
  const releaseTouch = (e: Event) => { if (isFinalTouchEnd(e)) pressed = false; };
  const clear = () => { pressed = false; };
  document.addEventListener('pointerup', release, true);
  document.addEventListener('pointercancel', release, true);
  document.addEventListener('touchend', releaseTouch, true);
  document.addEventListener('touchcancel', releaseTouch, true);
  document.addEventListener('click', (e) => { if (e.isTrusted) pressed = false; }, true);
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') pressed = false;
  });
  window.addEventListener('blur', clear);
  window.addEventListener('pagehide', clear);
}

export function primaryPointerIsDown(): boolean {
  return pressed;
}

export function notePressOwesClick(): void {
  pressed = true;
}

export function afterPressSettles(fn: () => void): void {
  if (!pressed) {
    setTimeout(fn, 0);
    return;
  }
  const pointerEnds = ['pointerup', 'pointercancel', 'click'] as const;
  const touchEnds = ['touchend', 'touchcancel'] as const;
  const winEnds = ['blur', 'pagehide'] as const;
  const finish = () => {
    for (const type of pointerEnds) document.removeEventListener(type, onPointerEnd, true);
    for (const type of touchEnds) document.removeEventListener(type, onTouchEnd, true);
    document.removeEventListener('visibilitychange', onVisibilityChange);
    for (const type of winEnds) window.removeEventListener(type, finish);
    setTimeout(fn, 0);
  };
  const onPointerEnd = (e: Event) => {
    if (isPrimaryPress(e)) finish();
  };
  const onTouchEnd = (e: Event) => {
    if (isFinalTouchEnd(e)) finish();
  };
  const onVisibilityChange = () => {
    if (document.visibilityState === 'hidden') finish();
  };
  for (const type of pointerEnds) document.addEventListener(type, onPointerEnd, true);
  for (const type of touchEnds) document.addEventListener(type, onTouchEnd, true);
  document.addEventListener('visibilitychange', onVisibilityChange);
  for (const type of winEnds) window.addEventListener(type, finish);
}
