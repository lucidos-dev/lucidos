import { Fragment, type ComponentChildren, type RefObject } from 'preact';
import { useRef } from 'preact/hooks';
import { isTextInput, keepFocusOnPress } from '../../utils/dom';
import { SearchField } from './SearchField';

export interface ControlOption {
  value: string;
  label: string;
  description?: string;
  drilldown?: boolean;
  section?: string;
  badge?: string;
}

export function sectionHeadingAt(options: readonly ControlOption[], index: number): string | null {
  const section = options[index]?.section;
  if (!section) return null;
  return index > 0 && options[index - 1].section === section ? null : section;
}

export function wrapHighlight(current: number, count: number, delta: 1 | -1): number {
  if (count <= 0) return 0;
  return (current + delta + count) % count;
}

export function selectedOptionIndex(
  options: readonly { value: string }[],
  currentValue: string,
): number {
  const idx = options.findIndex((o) => o.value === currentValue);
  return idx >= 0 ? idx : 0;
}

export function ControlFilter({
  value,
  placeholder,
  inputRef,
  onInput,
}: {
  value: string;
  placeholder: string;
  inputRef?: RefObject<HTMLInputElement>;
  onInput: (value: string) => void;
}) {
  return (
    <div class="control-filter-bar">
      <SearchField
        inputClass="control-filter"
        placeholder={placeholder}
        value={value}
        inputRef={inputRef}
        onInput={(e) => onInput(e.currentTarget.value)}
      />
    </div>
  );
}

export function ControlOptionList({
  label,
  options,
  currentValue,
  highlightIndex,
  disabled,
  listRef,
  filter,
  header,
  noMatches,
  back,
  onKeyDown,
  onPick,
  onHighlight,
}: {
  label: string;
  noMatches?: boolean;
  options: readonly ControlOption[];
  currentValue: string | null;
  highlightIndex: number;
  disabled?: boolean;
  listRef?: RefObject<HTMLDivElement>;
  filter?: {
    value: string;
    placeholder: string;
    inputRef?: RefObject<HTMLInputElement>;
    onInput: (value: string) => void;
  };
  header?: ComponentChildren;
  back?: { label: string; onBack: () => void };
  onKeyDown?: (e: KeyboardEvent) => void;
  onPick: (option: ControlOption) => void;
  onHighlight: (index: number) => void;
}) {
  const itemsRef = useRef<HTMLDivElement>(null);

  function handleKeyDown(e: KeyboardEvent) {
    onKeyDown?.(e);
    if (e.defaultPrevented || isTextInput(e.target)) return;
    const scroller = itemsRef.current;
    if (!scroller) return;
    if (e.key === 'PageDown' || e.key === 'PageUp') {
      e.preventDefault();
      if (options.length === 0) {
        scroller.scrollBy?.({ top: e.key === 'PageDown' ? scroller.clientHeight : -scroller.clientHeight });
        return;
      }
      const optionEls = Array.from(scroller.querySelectorAll<HTMLElement>('.control-option'));
      const base = Math.max(0, Math.min(options.length - 1, highlightIndex));
      const baseEl = optionEls[base];
      const page = scroller.clientHeight;
      let next = base;
      if (baseEl && page > 0) {
        const baseRect = baseEl.getBoundingClientRect();
        if (e.key === 'PageDown') {
          const limit = baseRect.top + page;
          for (let i = base + 1; i < optionEls.length; i++) {
            const rect = optionEls[i].getBoundingClientRect();
            const bottom = rect.top + (optionEls[i].offsetHeight || rect.height);
            next = i;
            if (bottom > limit) break;
          }
        } else {
          const baseBottom = baseRect.top + (baseEl.offsetHeight || baseRect.height);
          const limit = baseBottom - page;
          for (let i = base - 1; i >= 0; i--) {
            next = i;
            if (optionEls[i].getBoundingClientRect().top < limit) break;
          }
        }
      } else {
        next = e.key === 'PageDown'
          ? Math.min(options.length - 1, base + 1)
          : Math.max(0, base - 1);
      }
      if (next !== base) onHighlight(next);
      else scroller.scrollBy?.({ top: e.key === 'PageDown' ? page : -page });
    } else if (e.key === 'Home') {
      e.preventDefault();
      if (options.length > 0) onHighlight(0);
      scroller.scrollTo?.({ top: 0 });
    } else if (e.key === 'End') {
      e.preventDefault();
      if (options.length > 0) onHighlight(options.length - 1);
      scroller.scrollTo?.({ top: scroller.scrollHeight });
    }
  }

  return (
    <div class="control-list" tabIndex={0} ref={listRef} onKeyDown={handleKeyDown} data-surface-step={label}>
      {filter && <ControlFilter {...filter} />}
      <div class="control-list-items" ref={itemsRef}>
        {header}
        {back && (
          <button class="control-item control-back" onMouseDown={keepFocusOnPress} onClick={back.onBack}>
            <span class="control-back-glyph" aria-hidden="true">&#8249;</span>
            {back.label}
          </button>
        )}
        {!options[0]?.section && <div class="control-section-label">{label}</div>}
        {(noMatches ?? options.length === 0) && <div class="control-empty">No matches</div>}
        {options.map((opt, index) => {
          const isCurrent = opt.value === currentValue;
          const heading = sectionHeadingAt(options, index);
          return (
            <Fragment key={opt.value}>
            {heading && <div class="control-section-label">{heading}</div>}
            <button
              data-value={opt.value}
              class={`control-item control-option${index === highlightIndex ? ' control-item-active' : ''}${isCurrent ? ' control-option-current' : ''}`}
              disabled={disabled}
              onMouseDown={keepFocusOnPress}
              onClick={() => onPick(opt)}
              onMouseEnter={() => onHighlight(index)}
            >
              <span class="control-option-text">
                <span class="control-option-label">
                  {isCurrent && <span class="control-checkmark">&#10003;</span>}
                  {opt.label}
                  {opt.badge && <span class="label label-success control-option-badge">{opt.badge}</span>}
                </span>
                {opt.description && <span class="control-option-desc">{opt.description}</span>}
              </span>
              {opt.drilldown && (
                <span class="control-option-more" aria-hidden="true">&#8250;</span>
              )}
            </button>
            </Fragment>
          );
        })}
      </div>
    </div>
  );
}
