import { computed } from '@preact/signals';
import { activeThreadIsComposing, focusedThreadId, threadMap, welcomeDismissed } from './store';
import { getThreadEventsBump } from './threadActivity';
import { computeExchanges, type Exchange } from './thread-events';

export const activeExchanges = computed<Exchange[]>(() => {
  const id = focusedThreadId.value;
  if (!id) return [];
  getThreadEventsBump(id);
  const thread = threadMap.peek().get(id);
  if (!thread) return [];
  return computeExchanges(thread);
});

export const composeViewActive = computed(() => {
  const id = focusedThreadId.value;
  const isEmpty = activeExchanges.value.length === 0;
  return (!id && isEmpty) || activeThreadIsComposing.value || homeWelcomeActive.value;
});

export const homeWelcomeActive = computed(() => {
  const id = focusedThreadId.value;
  if (!id) return false;
  const thread = threadMap.value.get(id);
  return !!thread?.meta.home
    && thread.eventsLoaded
    && activeExchanges.value.length === 0
    && !welcomeDismissed.value;
});
