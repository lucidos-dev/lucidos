import { describe, expect, it, vi } from 'vitest';
import { USER_ACTION_EVENTS, watchUserAction } from './userAction';

describe('watchUserAction', () => {
  it('restricts USER_ACTION_EVENTS to non-programmatic user input events', () => {
    expect(USER_ACTION_EVENTS).toEqual(['wheel', 'touchmove', 'pointerdown', 'keydown']);
  });

  it('fires for each real user input event and stops after unsubscribe', () => {
    const handler = vi.fn();
    const stop = watchUserAction(handler);

    for (const type of USER_ACTION_EVENTS) {
      document.dispatchEvent(new Event(type, { bubbles: true }));
    }
    expect(handler).toHaveBeenCalledTimes(USER_ACTION_EVENTS.length);

    stop();
    for (const type of USER_ACTION_EVENTS) {
      document.dispatchEvent(new Event(type, { bubbles: true }));
    }
    expect(handler).toHaveBeenCalledTimes(USER_ACTION_EVENTS.length);
  });

  it('ignores programmatic scroll and focus events that app code can trigger', () => {
    const handler = vi.fn();
    const stop = watchUserAction(handler);

    for (const type of ['scroll', 'focus', 'focusin', 'blur']) {
      document.dispatchEvent(new Event(type, { bubbles: true }));
    }
    expect(handler).not.toHaveBeenCalled();

    stop();
  });
});
