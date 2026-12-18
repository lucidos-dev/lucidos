import { API, json, mutatingFetch, throwIfNotOk } from './_core';

export interface EventHookDefinition {
  name: string;
  event_type: string;
  condition?: unknown;
  script: string;
  timeout_secs?: number;
  arguments?: Record<string, { label: string; choices_script?: string }>;
}

export type EventHookArmMode = 'enforcing' | 'observing';

export type EventHookArmState = 'disarmed' | 'observing' | 'armed' | 'changed';

export interface EventHookArming {
  slug: string;
  event_type: string;
  content_hash: string;
  mode?: EventHookArmMode;
  armed_at: string;
}

export interface EventHookObservations7d {
  total: number;
  allowed: number;
  refused: number;
  needs_input: number;
  timed_out: number;
  crashed: number;
  invalid_answer: number;
  changed: number;
  unavailable: number;
}

export type EventHook = {
  arm_state: EventHookArmState;
  armed: EventHookArming | null;
  arm_refusal: string | null;
  observe_refusal?: string | null;
  remove_refusal: string | null;
  plugin_id?: string;
  observations_7d?: EventHookObservations7d;
} & (
  | {
      status: 'valid';
      slug: string;
      event_kind: 'thread' | 'system';
      definition: EventHookDefinition;
      content_hash: string;
      choices_timeout_secs?: number;
    }
  | { status: 'invalid'; slug: string; definition: EventHookDefinition | null; problems: string[] }
  | { status: 'missing'; slug: string }
);

export async function fetchEventHooks(): Promise<EventHook[]> {
  const { hooks } = await json<{ hooks: EventHook[] }>(`${API}/hooks`);
  return hooks;
}

async function actOnHook(method: 'POST' | 'DELETE', path: string, body: object = {}): Promise<void> {
  const resp = await mutatingFetch(`${API}/hooks/${path}`, {
    method,
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  await throwIfNotOk(resp);
}

export function armEventHook(hook: EventHook, mode?: EventHookArmMode): Promise<void> {
  const content_hash = hook.status === 'valid' ? hook.content_hash : null;
  const body = mode ? { content_hash, mode } : { content_hash };
  return actOnHook('POST', `${encodeURIComponent(hook.slug)}/arm`, body);
}

export function disarmEventHook(hook: EventHook): Promise<void> {
  return actOnHook('POST', `${encodeURIComponent(hook.slug)}/disarm`);
}

export function removeEventHook(hook: EventHook): Promise<void> {
  return actOnHook('DELETE', encodeURIComponent(hook.slug));
}
