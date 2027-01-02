import {
  previewUiScale,
  cancelUiScalePreview,
  setUiScale,
  currentUiScale,
  clampUiScale,
  UI_SCALE_DEFAULT,
} from '../../store/actions/preferences';
import { pageSignal, pageState } from '../../store/workspaceState';
import { pageTimeout } from '../../store/workspaceRun';

export const scaleModalOpen = pageSignal(false);
export const previewScale = pageSignal(100);

const SAVE_DEBOUNCE_MS = 500;

const saveTimeout = pageState<ReturnType<typeof setTimeout> | undefined>(undefined);

const scheduled = pageState<{ value: number; committed: boolean } | null>(null);

function scheduleSave(value: number, committed: boolean) {
  clearTimeout(saveTimeout.current);
  scheduled.current = { value, committed };
  saveTimeout.current = pageTimeout(flushScheduledSave, SAVE_DEBOUNCE_MS);
}

function flushScheduledSave() {
  clearTimeout(saveTimeout.current);
  const pending = scheduled.current;
  scheduled.current = null;
  if (pending) void setUiScale(pending.value);
}

function cancelScheduledSave() {
  clearTimeout(saveTimeout.current);
  scheduled.current = null;
}

export const SHORTCUT_LINGER_MS = 1500;

const lingerTimeout = pageState<ReturnType<typeof setTimeout> | undefined>(undefined);

function armLinger() {
  clearTimeout(lingerTimeout.current);
  lingerTimeout.current = pageTimeout(dismissScaleModal, SHORTCUT_LINGER_MS);
}

export function renewScaleModalLinger() {
  if (lingerTimeout.current !== undefined) armLinger();
}

function cancelLinger() {
  clearTimeout(lingerTimeout.current);
  lingerTimeout.current = undefined;
}

export function _resetScaleTimersForTesting(): void {
  cancelScheduledSave();
  cancelLinger();
  cancelUiScalePreview();
}

export function openScaleModal() {
  cancelLinger();
  previewScale.value = currentUiScale();
  scaleModalOpen.value = true;
}

export function closeScaleModal() {
  cancelLinger();
  scaleModalOpen.value = false;
  if (scheduled.current?.committed) {
    flushScheduledSave();
    return;
  }
  cancelScheduledSave();
  cancelUiScalePreview();
}

export function dismissScaleModal() {
  cancelLinger();
  cancelScheduledSave();
  if (previewScale.value !== currentUiScale()) void setUiScale(previewScale.value);
  else cancelUiScalePreview();
  scaleModalOpen.value = false;
}

function applyScaleChange(next: number) {
  const current = scaleModalOpen.value ? previewScale.value : currentUiScale();
  if (next === current) {
    renewScaleModalLinger();
    return;
  }
  previewScale.value = next;
  previewUiScale(next);
  if (scaleModalOpen.value) renewScaleModalLinger();
  else {
    scaleModalOpen.value = true;
    armLinger();
  }
  scheduleSave(next, false);
}

export function resetUiScale() {
  applyScaleChange(UI_SCALE_DEFAULT);
}

export function adjustUiScale(delta: number) {
  const base = scaleModalOpen.value ? previewScale.value : currentUiScale();
  applyScaleChange(clampUiScale(base + delta));
}

export function previewSliderValue(val: number) {
  cancelLinger();
  const clamped = clampUiScale(val);
  if (clamped === previewScale.value) return;
  previewScale.value = clamped;
  previewUiScale(clamped);
  if (scheduled.current) scheduled.current = { ...scheduled.current, value: clamped };
}

export function commitSliderValue(val: number) {
  cancelLinger();
  const clamped = clampUiScale(val);
  if (clamped !== previewScale.value) {
    previewScale.value = clamped;
    previewUiScale(clamped);
  }
  scheduleSave(clamped, true);
}
