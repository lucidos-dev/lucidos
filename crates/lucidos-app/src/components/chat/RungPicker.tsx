import { useSignal } from '@preact/signals';
import type { ComponentChildren } from 'preact';
import { useEffect, useRef } from 'preact/hooks';
import { useEscapeStep } from '../../hooks/useEscapeStep';
import { useFocusWhenPlaced } from '../../hooks/useFocusWhenPlaced';
import { whenStepSettled } from '../../hooks/panelStepMorph';
import { hasCoarsePointer, isTouchDevice } from '../../utils/viewport';
import { isTextInput } from '../../utils/dom';
import { ControlOptionList, selectedOptionIndex, wrapHighlight, type ControlOption } from '../shared/ControlOptionList';
import { pickerFocusTarget, pickerKeyAction, pickerShowsFilter } from '../shared/ModelSelectionPicker';
import { isTypeaheadKey } from '../shared/typeahead';
import { filterRungRows } from './rungRows';

export interface RungProviderStep {
  label: string;
  options: ControlOption[];
  current: string | null;
}

export function centredScrollTop(panel: HTMLElement, row: HTMLElement): number {
  const offset = row.getBoundingClientRect().top - panel.getBoundingClientRect().top;
  return Math.max(0, panel.scrollTop + offset - (panel.clientHeight - row.offsetHeight) / 2);
}

export function RungPicker({
  label,
  rows,
  current,
  disabled,
  header,
  back,
  keyboardHolder = null,
  providerStep,
  onPick,
}: {
  label: string;
  rows: readonly ControlOption[];
  current: string;
  disabled?: boolean;
  header?: ComponentChildren;
  back?: { label: string; onBack: () => void };
  keyboardHolder?: HTMLElement | null;
  providerStep?: (value: string) => RungProviderStep | null;
  onPick: (value: string, provider?: string) => void;
}) {
  const listRef = useRef<HTMLDivElement>(null);
  const filterRef = useRef<HTMLInputElement>(null);
  const filter = useSignal('');
  const searching = useSignal(false);
  const initialIndex = selectedOptionIndex(rows, current);
  const selection = useSignal<{ navigated: boolean; index: number; value: string | null }>({
    navigated: false,
    index: initialIndex,
    value: rows[initialIndex]?.value ?? null,
  });
  const openRung = useSignal<string | null>(null);
  const step = openRung.value === null ? null : providerStep?.(openRung.value) ?? null;
  const visible = filterRungRows(rows, filter.value);
  const shownRows = step ? step.options : visible;
  const showsFilter = pickerShowsFilter({
    searching: searching.value, touch: isTouchDevice(), keyboard: keyboardHolder !== null,
  });

  useFocusWhenPlaced(() => {
    const target = pickerFocusTarget({
      tierStep: step !== null, searching: searching.value, touch: hasCoarsePointer(),
      keyboard: keyboardHolder !== null,
    });
    if (target === 'holder') return keyboardHolder;
    if (target === 'filter') return filterRef.current;
    return target === 'list' ? listRef.current : null;
  }, [openRung.value, searching.value]);

  const placedKey = useRef<string | null>(null);
  const rowsKey = visible.map((r) => r.value).join('\0');

  const activeIndex = (() => {
    const sel = selection.value;
    if (step) return Math.max(0, Math.min(step.options.length - 1, sel.index));
    if (!sel.navigated && !searching.value && filter.value === '' && rows.length > 0 && current !== '') {
      return selectedOptionIndex(visible, current);
    }
    if (sel.value !== null) {
      const idx = visible.findIndex((r) => r.value === sel.value);
      if (idx >= 0) return idx;
    }
    return Math.max(0, Math.min(visible.length - 1, sel.index));
  })();

  function setHighlight(index: number, list: readonly ControlOption[], navigated = true) {
    selection.value = { navigated, index, value: list[index]?.value ?? null };
  }

  useEffect(() => {
    const syncKey = rows.length > 0 && current !== '' ? `${rowsKey}:${current}` : null;
    const needsCentre = !selection.value.navigated && syncKey !== null && placedKey.current !== syncKey;
    const row = listRef.current?.querySelector<HTMLElement>('.control-item-active');
    const scroller = row?.closest<HTMLElement>('.control-list-items, .control-dropdown');
    if (row && needsCentre) placedKey.current = syncKey;
    let rafId: number | null = null;
    whenStepSettled(row, () => {
      if (!row) return;
      if (needsCentre && scroller) {
        const align = () => { scroller.scrollTop = centredScrollTop(scroller, row); };
        align();
        rafId = requestAnimationFrame(align);
      } else {
        row.scrollIntoView({ block: 'nearest' });
      }
    });
    return () => {
      if (rafId !== null) cancelAnimationFrame(rafId);
    };
  }, [activeIndex, openRung.value, rowsKey, current]);

  function backToRungs() {
    const idx = Math.max(0, visible.findIndex((r) => r.value === openRung.value));
    setHighlight(idx, visible, true);
    openRung.value = null;
  }

  useEscapeStep(step ? backToRungs : back?.onBack ?? null);

  function choose(option: ControlOption) {
    if (step && openRung.value !== null) {
      onPick(openRung.value, option.value);
      return;
    }
    const opened = providerStep?.(option.value) ?? null;
    if (!opened) {
      onPick(option.value);
      return;
    }
    openRung.value = option.value;
    selection.value = {
      navigated: true,
      index: Math.max(0, opened.options.findIndex((o) => o.value === opened.current)),
      value: option.value,
    };
  }

  function handleKeyDown(e: KeyboardEvent) {
    const action = pickerKeyAction(e.key);
    if (action === null) {
      if (step || isTextInput(e.target) || !isTypeaheadKey(e)) return;
      e.preventDefault();
      e.stopPropagation();
      searching.value = true;
      const nextFilter = filter.value + e.key;
      filter.value = nextFilter;
      setHighlight(0, filterRungRows(rows, nextFilter), true);
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    if (action === 'choose') {
      const row = shownRows[activeIndex];
      if (row) choose(row);
    } else {
      const next = wrapHighlight(activeIndex, shownRows.length, action === 'next' ? 1 : -1);
      if (step) {
        selection.value = { navigated: true, index: next, value: selection.value.value };
      } else {
        setHighlight(next, visible, true);
      }
    }
  }

  if (step) {
    return (
      <ControlOptionList
        label={step.label}
        options={step.options}
        currentValue={step.current}
        highlightIndex={activeIndex}
        disabled={disabled}
        listRef={listRef}
        header={header}
        back={{ label: 'Rungs', onBack: backToRungs }}
        onKeyDown={handleKeyDown}
        onPick={choose}
        onHighlight={(i) => { selection.value = { navigated: true, index: i, value: selection.value.value }; }}
      />
    );
  }

  return (
    <ControlOptionList
      label={label}
      options={visible}
      currentValue={current}
      highlightIndex={activeIndex}
      disabled={disabled}
      listRef={listRef}
      header={header}
      back={back}
      filter={showsFilter ? {
        value: filter.value,
        placeholder: 'Filter models…',
        inputRef: filterRef,
        onInput: (value) => { filter.value = value; setHighlight(0, filterRungRows(rows, value), true); },
      } : undefined}
      onKeyDown={handleKeyDown}
      onPick={choose}
      onHighlight={(i) => setHighlight(i, visible, true)}
    />
  );
}
