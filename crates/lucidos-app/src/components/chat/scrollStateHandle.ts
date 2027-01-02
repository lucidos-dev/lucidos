import type * as ScrollStateModule from './shellScrollState';
import type { DeepLinkOptions, EventDeepLinkOptions } from './scrollState';
import { pageState, workspaceState } from '../../store/workspaceState';

type ScrollState = typeof ScrollStateModule;

const scrollState = pageState<ScrollState | null>(null);
const queued = workspaceState<((module: ScrollState) => void)[]>(() => []);

export function provideScrollState(module: ScrollState): void {
  scrollState.current = module;
  for (const call of queued.current.splice(0)) call(module);
}

function tell(call: (module: ScrollState) => void): void {
  if (scrollState.current) call(scrollState.current);
  else queued.current.push(call);
}

export function stopFollowingBottom(): void {
  tell((s) => s.stopFollowingBottom());
}

export function clearPendingEventScroll(): void {
  tell((s) => s.clearPendingEventScroll());
}

export function scrollToEventAndPulse(eventId: string, opts?: EventDeepLinkOptions): void {
  tell((s) => s.scrollToEventAndPulse(eventId, opts));
}

export function scrollToChangeAndPulse(changeId: string, opts?: DeepLinkOptions): void {
  tell((s) => s.scrollToChangeAndPulse(changeId, opts));
}

export function followSentMessage(): void {
  tell((s) => s.followSentMessage());
}

export function isEventInViewport(eventId: string): boolean {
  return scrollState.current?.isEventInViewport(eventId) ?? false;
}

export function isReplyEndInViewport(threadId: string, eventId?: string): boolean {
  return scrollState.current?.isReplyEndInViewport(threadId, eventId) ?? false;
}

export function lastExchangeOf(threadId: string, eventId?: string): HTMLElement | null {
  return scrollState.current?.lastExchangeOf(threadId, eventId) ?? null;
}

export function deepLinkAnchorInThread(...args: Parameters<ScrollState['deepLinkAnchorInThread']>): string | null {
  if (!scrollState.current) throw new Error('Cannot resolve an event anchor before scroll state is ready');
  return scrollState.current.deepLinkAnchorInThread(...args);
}
