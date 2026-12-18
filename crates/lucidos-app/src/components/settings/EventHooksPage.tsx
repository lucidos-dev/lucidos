import { useEffect, useState } from 'preact/hooks';
import {
  armEventHook,
  disarmEventHook,
  fetchEventHooks,
  removeEventHook,
  type EventHook,
  type EventHookArmMode,
} from '../../api/client';
import { LoadingFade } from '../shared/LoadingFade';
import { ListSkeletonOf, SkBlock, SkText } from '../shared/Skeleton';
import { LoadableError } from '../shared/LoadableError';
import { TrashIcon } from '../shared/icons';
import { eventHooksVersion, showConfirm, showToast } from '../../store/store';
import { toFailed, loadingIfFresh, type Loadable } from '../../store/types';
import { useDelayedLoading } from '../../hooks/useDelayedLoading';
import { useVersionedRefresh } from '../../hooks/useVersionedRefresh';
import { usePanelRefresh } from '../../hooks/usePanelRefresh';

export type EventHookState = 'Disarmed' | 'Observing' | 'Armed' | 'Changed' | 'Missing';

export function hookState(hook: EventHook): EventHookState {
  if (hook.status === 'missing') return 'Missing';
  switch (hook.arm_state) {
    case 'disarmed': return 'Disarmed';
    case 'observing': return 'Observing';
    case 'armed': return 'Armed';
    case 'changed': return 'Changed';
  }
}

function definitionOf(hook: EventHook) {
  return hook.status === 'missing' ? null : hook.definition;
}

export function hookTitle(hook: EventHook): string {
  return definitionOf(hook)?.name ?? hook.slug;
}

function hookEventType(hook: EventHook): string | null {
  return definitionOf(hook)?.event_type ?? hook.armed?.event_type ?? null;
}

export function hookVerbs(hook: EventHook): { observe: boolean; arm: boolean; disarm: boolean } {
  const state = hookState(hook);
  return {
    observe: state === 'Disarmed' || state === 'Changed' || state === 'Armed',
    arm: state === 'Disarmed' || state === 'Changed' || state === 'Observing',
    disarm: hook.armed !== null,
  };
}

export function hookArmRefusal(hook: EventHook): string | null {
  if (hook.status !== 'valid') return hook.arm_refusal;
  if (hook.arm_state === 'armed') return null;
  return hook.arm_refusal;
}

export function hookObserveRefusal(hook: EventHook): string | null {
  if (hook.observe_refusal === undefined) return hookArmRefusal(hook);
  if (hook.status !== 'valid') return hook.observe_refusal;
  if (hook.arm_state === 'observing') return null;
  return hook.observe_refusal;
}

export function observationsSummaryLine(hook: EventHook): string | null {
  if (hookState(hook) !== 'Observing') return null;
  const obs = hook.observations_7d;
  if (!obs || obs.total === 0) return '7d: No observations yet';
  const parts = [
    `${obs.allowed} allowed`,
    `${obs.refused} refused`,
    `${obs.timed_out} timeouts`,
  ];
  if (obs.needs_input > 0) parts.push(`${obs.needs_input} needs input`);
  const failures = obs.crashed + obs.invalid_answer + obs.unavailable;
  if (failures > 0) parts.push(`${failures} failed`);
  return `7d: ${parts.join(' \u00b7 ')}`;
}

export function staleArmingLine(hook: EventHook): string | null {
  const wasObserving = hook.armed?.mode === 'observing';
  switch (hookState(hook)) {
    case 'Changed':
      return wasObserving
        ? 'It changed since it started observing, so Lucidos stopped running it without blocking work. Observe or arm it again, or turn it off.'
        : 'It changed since it was armed, so Lucidos refuses its events until you arm it again or disarm it.';
    case 'Missing':
      return wasObserving
        ? 'Its folder is gone from data/hooks/, so Lucidos stopped running it without blocking work. Turn it off or remove it.'
        : 'Its folder is gone from data/hooks/, so Lucidos refuses its events until you disarm or remove it.';
    default:
      return null;
  }
}

export function confirmObserving(hook: EventHook): Promise<boolean> {
  const stepDown = hook.arm_state === 'armed';
  const body = stepDown
    ? `Lucidos will stop blocking ${hookEventType(hook)} events and run its script in the background as a dry run. `
      + 'Observing binds its current definition and script, so an edit leaves it changed until you confirm again.'
    : `Lucidos runs its script in the background for each ${hookEventType(hook)} event without blocking work and records what it would have decided. `
      + 'Observing binds its current definition and script, so an edit leaves it changed until you confirm again.';
  return showConfirm(
    `Observe the event hook "${hookTitle(hook)}"?\n\n${body}`,
    'Observe',
    { variant: 'default' },
  );
}

export function confirmArming(hook: EventHook): Promise<boolean> {
  return showConfirm(
    `Arm the event hook "${hookTitle(hook)}"?\n\n` +
      `From then on, Lucidos asks its script before it records each ${hookEventType(hook)} ` +
      'event, and the script can stop that event. Arming binds its current definition and ' +
      'script, so an edit leaves it changed until you arm it again.',
    'Arm',
    { variant: 'default' },
  );
}

export function confirmRemoval(hook: EventHook): Promise<boolean> {
  if (hook.status === 'missing') {
    return showConfirm(
      `Remove the event hook "${hookTitle(hook)}"?\n\nIts folder is gone already, so this ends its arming.`,
      'Remove',
      { variant: 'default' },
    );
  }
  return showConfirm(
    `Remove the event hook "${hookTitle(hook)}"?\n\n` +
      `Lucidos deletes its folder, data/hooks/${hook.slug}/, and commits that. Any arming of it ends.`,
    'Remove',
    { variant: 'danger' },
  );
}

function failed(e: unknown) {
  showToast(e instanceof Error ? e.message : 'That did not work', 'error');
}

function activeSegmentOf(hook: EventHook | undefined): 'off' | 'observing' | 'armed' | null {
  if (!hook) return null;
  switch (hookState(hook)) {
    case 'Disarmed': return 'off';
    case 'Observing': return 'observing';
    case 'Armed': return 'armed';
    case 'Changed':
    case 'Missing':
      return null;
  }
}

function EventHookRow({ hook, onChanged = () => {} }: { hook?: EventHook; onChanged?: () => void }) {
  const [busy, setBusy] = useState(false);
  const state = hook ? hookState(hook) : null;
  const active = activeSegmentOf(hook);
  const eventType = hook ? hookEventType(hook) : null;
  const staleArming = hook ? staleArmingLine(hook) : null;
  const summary = hook ? observationsSummaryLine(hook) : null;
  const armRefusal = hook ? hookArmRefusal(hook) : null;
  const observeRefusal = hook ? hookObserveRefusal(hook) : null;
  const refusalLine = armRefusal ?? observeRefusal;
  const removeRefusal = hook?.remove_refusal ?? null;
  const showStateChip = state === 'Changed' || state === 'Missing';

  async function act(verb: (hook: EventHook) => Promise<void>, confirm?: (hook: EventHook) => Promise<boolean>) {
    if (!hook || (confirm && !(await confirm(hook)))) return;
    setBusy(true);
    try {
      await verb(hook);
    } catch (e) {
      failed(e);
    } finally {
      setBusy(false);
      onChanged();
    }
  }

  function pickMode(mode: EventHookArmMode) {
    if (!hook || busy) return;
    if (mode === 'observing' && (active === 'observing' || observeRefusal)) return;
    if (mode === 'enforcing' && (active === 'armed' || armRefusal)) return;
    const confirm = mode === 'observing' ? confirmObserving : confirmArming;
    void act(async (h) => { await armEventHook(h, mode); }, confirm);
  }

  function pickOff() {
    if (!hook || busy || active === 'off' || !hook.armed) return;
    void act(disarmEventHook);
  }

  return (
    <div class="list-row">
      <div class="list-row-info">
        <SkText class="title" as="div" w="9rem">{hook && hookTitle(hook)}</SkText>
        <SkText class="list-row-details" as="div" w="14rem">
          {hook && (
            <>
              {showStateChip && <span>{state}</span>}
              {eventType && <span>{eventType}</span>}
              <span><code>{hook.slug}</code></span>
              {hook.plugin_id && <span>From {hook.plugin_id}</span>}
            </>
          )}
        </SkText>
        {summary && (
          <div class="list-row-details">{summary}</div>
        )}
        {staleArming && (
          <div class="list-row-details list-row-details-prose error-text">{staleArming}</div>
        )}
        {hook?.status === 'invalid' && hook.problems.map((problem) => (
          <div key={problem} class="list-row-details list-row-details-prose error-text">{problem}</div>
        ))}
        {refusalLine && <div class="list-row-details list-row-details-prose">{refusalLine}</div>}
        {removeRefusal && <div class="list-row-details list-row-details-prose">{removeRefusal}</div>}
      </div>
      <div class="list-row-actions">
        <SkBlock w="11rem" h="2rem" round>
          <div
            class="segmented-control"
            role="group"
            aria-label={hook ? `Mode for ${hookTitle(hook)}` : 'Hook mode'}
          >
            <button
              type="button"
              aria-pressed={active === 'off'}
              class={`segmented-btn ${active === 'off' ? 'active' : ''}`}
              disabled={busy}
              onClick={pickOff}
            >
              Off
            </button>
            <button
              type="button"
              aria-pressed={active === 'observing'}
              class={`segmented-btn ${active === 'observing' ? 'active' : ''}`}
              disabled={busy || !!observeRefusal}
              onClick={() => pickMode('observing')}
            >
              Observe
            </button>
            <button
              type="button"
              aria-pressed={active === 'armed'}
              class={`segmented-btn ${active === 'armed' ? 'active' : ''}`}
              disabled={busy || !!armRefusal}
              onClick={() => pickMode('enforcing')}
            >
              Arm
            </button>
          </div>
        </SkBlock>
        {hook && !hook.plugin_id && (
          <button
            type="button"
            class="icon-btn"
            aria-label={`Remove ${hookTitle(hook)}`}
            disabled={busy || !!removeRefusal}
            onClick={() => void act(removeEventHook, confirmRemoval)}
          >
            <TrashIcon />
          </button>
        )}
      </div>
    </div>
  );
}

export function EventHooksPage() {
  const [loadable, setLoadable] = useState<Loadable<EventHook[]>>({ status: 'not-loaded' });
  const showLoading = useDelayedLoading(loadable);

  function reload(): Promise<void> {
    setLoadable(loadingIfFresh);
    return fetchEventHooks()
      .then((rows) => setLoadable({ status: 'loaded', data: rows }))
      .catch((e: unknown) => setLoadable(toFailed(e)));
  }

  useEffect(() => { void reload(); }, []);
  usePanelRefresh('event-hooks', reload);
  useVersionedRefresh(eventHooksVersion.value, false, reload);

  return (
    <div class="settings-section">
      <p class="settings-section-desc">
        Scripts Lucidos asks before it records an event. Each lives under data/hooks/.
        Observe runs a hook in the background without blocking; Arm lets it stop progress.
      </p>
      {loadable.status === 'failed' && <LoadableError noun="event hooks" error={loadable.error} />}
      <LoadingFade
        showSkeleton={showLoading}
        skeleton={<ListSkeletonOf count={2} containerClass="list-rows" row={() => <EventHookRow />} />}
      >
        {loadable.status === 'loaded' && (
          <div class="list-rows">
            {loadable.data.length === 0 && <div class="empty-state">No event hooks yet.</div>}
            {loadable.data.map((hook) => (
              <EventHookRow key={hook.slug} hook={hook} onChanged={reload} />
            ))}
          </div>
        )}
      </LoadingFade>
    </div>
  );
}
