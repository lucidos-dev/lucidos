import { runTimeout } from '../workspaceRun';
import { pageSetup, workspaceSignal, workspaceState } from '../workspaceState';

import { effect } from '@preact/signals';
import type { FindResult } from '@lucidos/find';
import {
  filePreviewEditing, filePreviewSource, findRequest, focusedPane, focusedThreadId, lineScrollTarget, mobileView,
  panelOverlay, threadMap,
} from '../store';
import { MIN_FIND_QUERY_CHARS, findQueryChars } from './find-request';
import { parseRepoPath } from '../repoPath';
import { dataPreviewBody, repoPreviewBody } from '../../components/files/previewBody';
import { lazyModule, whenLoaded, type PendingOpen } from '../../utils/lazyComponent';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { holdSoftwareKeyboard } from '../../utils/softwareKeyboard';
import { hasCoarsePointer, isMobile } from '../../utils/viewport';

export const findTargets = lazyModule(() => import('./find-targets'));
pageSetup(() => prefetchWhenIdle(findTargets));

export type FindSurface = 'content' | 'thread';

export type FindBarResult =
  | { status: 'idle' }
  | { status: 'too-short' }
  | { status: 'found'; total: number; current: number; capped: boolean }
  | { status: 'unsearchable'; message: string };

export const findSurface = workspaceSignal<FindSurface | null>(() => null);
export const findQuery = workspaceSignal(() => '');
export const findResult = workspaceSignal<FindBarResult>(() => ({ status: 'idle' }));
export const findFocusRequest = workspaceSignal(() => 0);

const TYPING_DEBOUNCE_MS = 120;

export interface FindTarget {
  run(query: string, step?: 1 | -1, fromLine?: number): Promise<FindResult | null>;
  clear(): void;
  unsearchable: string;
}

export type ContentFindKind = 'app' | 'preview-frame' | 'page';

export function contentFindKind(): ContentFindKind | null {
  const overlay = panelOverlay.value;
  if (overlay?.type === 'app-ui') return 'app';
  if (overlay?.type !== 'file-preview') return null;
  const repo = parseRepoPath(overlay.path);
  if (repo) {
    if (repo.mode === 'diff') return 'page';
    const body = repoPreviewBody(overlay.path, { sourceToggle: filePreviewSource.value });
    return body === 'markdown' || body === 'csv' || body === 'source' ? 'page' : null;
  }
  const body = dataPreviewBody(overlay.path, {
    sourceToggle: filePreviewSource.value,
    editing: filePreviewEditing.value,
  });
  if (body === 'html') return 'preview-frame';
  return body === 'markdown' || body === 'csv' || body === 'slides' || body === 'source' ? 'page' : null;
}

function transcriptSearchable(threadId: string): boolean {
  const thread = threadMap.value.get(threadId);
  return !!thread && thread.meta.state !== 'composing';
}

function searchable(surface: FindSurface): boolean {
  if (surface === 'content') return contentFindKind() !== null;
  const threadId = focusedThreadId.value;
  return !!threadId && transcriptSearchable(threadId);
}

function targetFor(surface: FindSurface): FindTarget | null {
  if (!searchable(surface)) return null;
  const targets = findTargets.get();
  if (surface === 'thread') return targets.threadTarget(focusedThreadId.value!);
  return targets.contentTarget(contentFindKind()!);
}

export function focusedFindSurface(): FindSurface | null {
  const pane = isMobile() ? mobileView.value : focusedPane.value;
  if (pane !== 'content' && pane !== 'thread') return null;
  return searchable(pane) ? pane : null;
}

export function findAvailable(surface: FindSurface): boolean {
  return searchable(surface);
}

const typingTimer = workspaceState<ReturnType<typeof setTimeout> | null>(() => null);
const latestTicket = workspaceState(() => 0);
const activeTarget = workspaceState<FindTarget | null>(() => null);
const stopLandingWait = workspaceState(() => (): void => {});
const landingTicket = workspaceState<number | null>(() => null);
const pendingOpen = workspaceState<PendingOpen | null>(() => null);
const pendingSurface = workspaceState<FindSurface | null>(() => null);

function cancelTyping(): void {
  if (typingTimer.current !== null) clearTimeout(typingTimer.current);
  typingTimer.current = null;
}

function run(step?: 1 | -1, fromLine?: number): Promise<void> {
  cancelTyping();
  const ticket = ++latestTicket.current;
  const query = findQuery.value;
  const surface = findSurface.value;
  const target = surface ? targetFor(surface) : null;
  const chars = findQueryChars(query);
  if (chars < MIN_FIND_QUERY_CHARS) {
    activeTarget.current?.clear();
    findResult.value = chars === 0 ? { status: 'idle' } : { status: 'too-short' };
    return Promise.resolve();
  }
  if (!target) {
    findResult.value = { status: 'unsearchable', message: 'Nothing here can be searched' };
    return Promise.resolve();
  }
  activeTarget.current = target;
  const unsearchable: FindBarResult = { status: 'unsearchable', message: target.unsearchable };
  return Promise.resolve()
    .then(() => target.run(query, step, fromLine))
    .then(
      (count) => {
        if (ticket === latestTicket.current) findResult.value = count ? { status: 'found', ...count } : unsearchable;
      },
      () => {
        if (ticket === latestTicket.current) findResult.value = unsearchable;
      },
    );
}

export function openFind(surface: FindSurface, { focus = true }: { focus?: boolean } = {}): void {
  openFindThen(surface, focus, () => {});
}

function openFindThen(surface: FindSurface, focus: boolean, then: () => void): void {
  if (focus) holdSoftwareKeyboard();
  pendingOpen.current?.cancel();
  pendingSurface.current = surface;
  pendingOpen.current = whenLoaded(findTargets, () => {
    if (findSurface.value && findSurface.value !== surface) closeFind();
    findSurface.value = surface;
    if (focus) findFocusRequest.value++;
    then();
  }, null);
}

function takeBackOpen(surface?: FindSurface): boolean {
  if (!pendingOpen.current?.pending || (surface && pendingSurface.current !== surface)) return false;
  pendingOpen.current.cancel();
  return true;
}

export function endFindOn(surface: FindSurface): void {
  if (findSurface.value === surface) closeFind();
  else takeBackOpen(surface);
}

export function takeFindRequest(surface: FindSurface, scope: string): void {
  const request = findRequest.peek();
  if (request?.scope !== scope) return;
  findRequest.value = null;
  openFindThen(surface, !hasCoarsePointer(), () => {
    cancelTyping();
    findQuery.value = request.query;
    runAfterLineLanding(request.line);
  });
}

function runAfterLineLanding(line: number): void {
  stopLandingWait.current();
  const ticket = ++latestTicket.current;
  landingTicket.current = ticket;
  const stop = effect(() => {
    if (lineScrollTarget.value !== null) return;
    queueMicrotask(() => {
      stop();
      if (ticket === latestTicket.current) void run(undefined, line);
    });
  });
  stopLandingWait.current = stop;
}

export function toggleFocusedFind(): void {
  if (takeBackOpen()) return;
  if (findSurface.value) {
    closeFind();
    return;
  }
  const surface = focusedFindSurface();
  if (surface) openFind(surface);
}

export function toggleFind(surface: FindSurface): void {
  if (takeBackOpen(surface)) return;
  if (findSurface.value === surface) closeFind();
  else openFind(surface);
}

export function closeFind(): void {
  if (!findSurface.value) return;
  activeTarget.current?.clear();
  resetFind();
}

export function resetFind(): void {
  pendingOpen.current?.cancel();
  cancelTyping();
  stopLandingWait.current();
  latestTicket.current++;
  activeTarget.current = null;
  findSurface.value = null;
  findQuery.value = '';
  findResult.value = { status: 'idle' };
}

export function setFindQuery(query: string): void {
  findQuery.value = query;
  cancelTyping();
  typingTimer.current = runTimeout(() => void run(), TYPING_DEBOUNCE_MS);
}

export function stepFind(step: 1 | -1): Promise<void> {
  if (landingTicket.current === latestTicket.current) return Promise.resolve();
  return run(step);
}

export function rerunFindOn(surface: FindSurface): Promise<void> {
  if (findSurface.value !== surface) return Promise.resolve();
  findResult.value = { status: 'idle' };
  return run();
}

export function findStatusText(result: FindBarResult): string {
  switch (result.status) {
    case 'idle': return '';
    case 'too-short': return `Type ${MIN_FIND_QUERY_CHARS}+ characters`;
    case 'unsearchable': return result.message;
    case 'found': {
      if (result.total === 0) return 'No matches';
      const total = `${result.total}${result.capped ? '+' : ''}`;
      if (result.current === 0) return `${total} ${result.total === 1 ? 'match' : 'matches'}`;
      return `${result.current} of ${total}`;
    }
  }
}
