import { workspaceMap, workspaceSignal } from './workspaceState';
import { WIDGET_SIZES } from '@lucidos/engine-constants';
import type { WidgetSize } from './types';

export const WIDGET_SIZE_SUGGESTIONS_STORAGE_KEY = 'lucidos-widget-size-suggestions';
export const MAX_WIDGET_SIZE_SUGGESTIONS = 100;

const version = workspaceSignal(() => 0);
const memoryFallback = workspaceMap<string, WidgetSize>();

function isWidgetSize(value: unknown): value is WidgetSize {
  return WIDGET_SIZES.includes(value as WidgetSize);
}

function readStoredEntries(): Array<[string, WidgetSize]> | null {
  try {
    const raw = localStorage.getItem(WIDGET_SIZE_SUGGESTIONS_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const entries: Array<[string, WidgetSize]> = [];
    for (const item of parsed) {
      if (Array.isArray(item) && typeof item[0] === 'string' && isWidgetSize(item[1])) {
        entries.push([item[0], item[1]]);
      }
    }
    return entries;
  } catch {
    return null;
  }
}

function rememberInMemory(instance: string, size: WidgetSize): void {
  memoryFallback.delete(instance);
  memoryFallback.set(instance, size);
  while (memoryFallback.size > MAX_WIDGET_SIZE_SUGGESTIONS) {
    const oldest = memoryFallback.keys().next().value;
    if (oldest === undefined) break;
    memoryFallback.delete(oldest);
  }
}

export function rememberedWidgetSize(instance: string): WidgetSize | undefined {
  void version.value;
  const entries = readStoredEntries();
  if (entries !== null) {
    for (let i = entries.length - 1; i >= 0; i -= 1) {
      if (entries[i][0] === instance) return entries[i][1];
    }
  }
  return memoryFallback.get(instance);
}

export function rememberWidgetSize(instance: string, size: WidgetSize): void {
  const entries = readStoredEntries();
  if (entries !== null) {
    const next = entries.filter(([key]) => key !== instance);
    next.push([instance, size]);
    const bounded = next.slice(-MAX_WIDGET_SIZE_SUGGESTIONS);
    try {
      localStorage.setItem(WIDGET_SIZE_SUGGESTIONS_STORAGE_KEY, JSON.stringify(bounded));
      memoryFallback.delete(instance);
      version.value += 1;
      return;
    } catch {
      rememberInMemory(instance, size);
      version.value += 1;
      return;
    }
  }
  rememberInMemory(instance, size);
  version.value += 1;
}

export function _resetWidgetSizeSuggestionsForTesting(): void {
  memoryFallback.clear();
  version.value = 0;
}
