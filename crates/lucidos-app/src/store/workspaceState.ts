import { batch, effect, signal, type Signal } from '@preact/signals';

type Effect = () => void | (() => void);

export interface Cell<T> {
  current: T;
}

const creators: (() => void)[] = [];
const effects: { start: () => void; stop: () => void }[] = [];
let effectsRunning = true;

export function workspaceReset(assignFirstValues: () => void): void {
  creators.push(assignFirstValues);
}

export function workspaceSignal<T>(first: () => T): Signal<T> {
  const state = signal(first());
  workspaceReset(() => { state.value = first(); });
  return state;
}

export function workspaceState<T>(first: () => T): Cell<T> {
  const cell = { current: first() };
  workspaceReset(() => { cell.current = first(); });
  return cell;
}

export function workspaceMap<K, V>(first: () => Iterable<readonly [K, V]> = () => []): Map<K, V> {
  const map = new Map(first());
  workspaceReset(() => {
    map.clear();
    for (const [key, value] of first()) map.set(key, value);
  });
  return map;
}

export function workspaceSet<T>(first: () => Iterable<T> = () => []): Set<T> {
  const set = new Set(first());
  workspaceReset(() => {
    set.clear();
    for (const value of first()) set.add(value);
  });
  return set;
}

export function workspaceEffect(run: Effect): void {
  let dispose: (() => void) | null = null;
  const entry = {
    start: () => { dispose ??= effect(run); },
    stop: () => {
      dispose?.();
      dispose = null;
    },
  };
  effects.push(entry);
  if (effectsRunning) entry.start();
}

export function workspaceOwned<T>(resetsItself: T): T {
  return resetsItself;
}

export function pageSignal<T>(first: T): Signal<T> {
  return signal(first);
}

export function pageState<T>(first: T): Cell<T> {
  return { current: first };
}

export function pageOwned<T>(value: T): T {
  return value;
}

export function pageEffect(run: Effect): () => void {
  return effect(run);
}

export function pageSetup(install: () => unknown): void {
  install();
}

export function stopWorkspaceEffects(): void {
  effectsRunning = false;
  for (const entry of effects) entry.stop();
}

export function createWorkspaceState(): void {
  batch(() => { for (const create of creators) create(); });
}

export function startWorkspaceEffects(): void {
  effectsRunning = true;
  for (const entry of effects) entry.start();
}
