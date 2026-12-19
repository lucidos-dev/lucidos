import type { ComponentChildren, ComponentType, JSX, RefObject } from 'preact';
import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { keepFocusOnPress } from '../../../crates/lucidos-app/src/utils/dom';
import { useAnchoredPosition } from '../../../crates/lucidos-app/src/hooks/useAnchoredPopover';
import { DropdownChevron, dropdownPanelStyle } from '../../../crates/lucidos-app/src/components/shared/dropdownPresentation';
import { filterListItems, useListFilter } from '../../../crates/lucidos-app/src/components/shared/useListFilter';
import { isTypeaheadKey } from '../../../crates/lucidos-app/src/components/shared/typeahead';

export interface DropdownOption {
  value: string;
  label: string;
  disabled?: boolean;
  description?: string;
  danger?: boolean;
}

export interface DropdownPanelProps {
  open: boolean;
  anchor: HTMLElement | null;
  trigger: HTMLButtonElement | null;
  close: () => void;
  panelRef: RefObject<HTMLDivElement>;
  style: JSX.CSSProperties;
  listboxId: string;
  children: ComponentChildren;
}

export interface DropdownFilterProps {
  inputRef: RefObject<HTMLInputElement>;
  value: string;
  onInput: JSX.InputEventHandler<HTMLInputElement>;
  onKeyDown: (event: KeyboardEvent) => void;
}

interface HostPolicy {
  kind: 'host';
  Filter: ComponentType<DropdownFilterProps>;
  isTouch: () => boolean;
  holdKeyboard: () => HTMLElement | null;
  returnKeyboard: (field: HTMLElement | null, menu: HTMLElement | null) => boolean;
  freeText?: boolean;
  restoreFocusOnSelect?: boolean;
  markCurrent?: boolean;
  onOpen?: () => void;
  onClose?: () => void;
  onSearch?: (query: string) => void;
  searchStatus?: string | null;
}

export interface DropdownControls {
  open(): void;
  close(): void;
}

interface ComboboxPolicy {
  kind: 'select';
  triggerRole: 'combobox';
  mount: HTMLDivElement;
  required?: boolean;
  invalid?: boolean;
  selectedIndex?: number;
  controls: { current: DropdownControls | null };
}

interface DropdownCoreProps {
  options: DropdownOption[];
  value: string | undefined;
  onChange: (value: string, index?: number) => void;
  disabled?: boolean;
  placeholder?: string;
  class?: string;
  id?: string;
  ariaLabel?: string;
  ariaLabelledBy?: string;
  Panel: ComponentType<DropdownPanelProps>;
  policy: HostPolicy | ComboboxPolicy;
}

export function openMenuFocusTarget(opts: {
  freeText: boolean;
  searching: boolean;
  positioned: boolean;
  touch: boolean;
}): 'input' | 'filter' | 'trigger' | null {
  if (opts.freeText) return 'input';
  if (opts.searching) return opts.positioned ? 'filter' : null;
  return opts.touch ? null : 'trigger';
}

function nextEnabledIndex(options: DropdownOption[], start: number, step: 1 | -1, wrap = false): number {
  const len = options.length;
  for (let i = start + step, n = 0; n < len; i += step, n++) {
    if (!wrap && (i < 0 || i >= len)) break;
    const index = (i + len) % len;
    if (!options[index].disabled) return index;
  }
  return start >= 0 && start < len ? start : -1;
}

export function DropdownCore({ options, value, onChange, disabled, placeholder, class: className,
  id, ariaLabel, ariaLabelledBy, Panel, policy }: DropdownCoreProps) {
  const sdk = policy.kind === 'select' ? policy : null;
  const host = policy.kind === 'host' ? policy : null;
  const freeText = !!host?.freeText;
  const onSearch = host?.onSearch;
  const [anchor, setAnchor] = useState<HTMLElement | null>(null);
  const [highlight, setHighlight] = useState<{ index: number; value?: string }>({ index: -1 });
  function highlightAt(index: number) {
    setHighlight({ index, value: sdk ? options[index]?.value : undefined });
  }
  const [draft, setDraft] = useState(value ?? '');
  const ref = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const draftRef = useRef(draft);
  const lastCommittedRef = useRef(value);
  const keyboardHolderRef = useRef<HTMLElement | null>(null);
  const typeahead = useRef({ prefix: '', until: 0 });
  const selectedIndex = sdk?.selectedIndex ?? options.findIndex(o => o.value === value);
  const selected = options[selectedIndex];
  const showPlaceholder = !!placeholder && (!selected || (sdk && !selected.label));
  const open = anchor !== null;
  const pos = useAnchoredPosition(host ? anchor : null, menuRef);
  const filterOptions = (query: string) => sdk || onSearch ? options : filterListItems(options, query);
  const listFilter = useListFilter({
    enabled: !!host && !freeText,
    escape: !!host && open && !freeText,
    onChange: query => {
      if (onSearch) {
        highlightAt(-1);
        onSearch(query);
      } else {
        highlightAt(nextEnabledIndex(filterOptions(query), -1, 1));
      }
    },
  });
  const { query, inputRef: filterRef, searching, setQuery: setFilter } = listFilter;
  const filter = query.value;
  const filtered = filterOptions(filter);
  function defaultHighlight(items: DropdownOption[]) {
    const current = sdk ? (selected && !selected.disabled ? selectedIndex : -1)
      : items.findIndex(o => o.value === value && !o.disabled);
    return current >= 0 ? current : nextEnabledIndex(items, -1, 1);
  }
  const highlighted = options[highlight.index];
  const sdkIndex = !sdk || highlight.index < 0 ? -1
    : highlighted && highlighted.value === highlight.value && !highlighted.disabled ? highlight.index
    : options.findIndex(o => o.value === highlight.value && !o.disabled);
  const focusedIndex = sdk ? (sdkIndex >= 0 ? sdkIndex : defaultHighlight(filtered)) : highlight.index;
  const listboxId = `${id}-listbox`;
  const optionId = (i: number) => `${listboxId}-option-${i}`;

  useEffect(() => {
    lastCommittedRef.current = value;
    if (!open && freeText) setDraftValue(value ?? '');
  }, [value, open, freeText]);

  function setDraftValue(v: string) {
    draftRef.current = v;
    setDraft(v);
  }

  function commitDraft(explicit = draftRef.current) {
    const trimmed = explicit.trim();
    if (trimmed && trimmed !== lastCommittedRef.current) {
      lastCommittedRef.current = trimmed;
      onChange(trimmed);
    }
    setDraftValue(trimmed || lastCommittedRef.current || '');
  }

  useEffect(() => {
    if (!open) return;
    const target = sdk ? 'trigger' : openMenuFocusTarget({
      freeText, searching: searching || keyboardHolderRef.current !== null,
      positioned: pos !== null, touch: host?.isTouch() ?? false,
    });
    if (target === 'input') {
      const frame = requestAnimationFrame(() => {
        if (inputRef.current && document.activeElement !== inputRef.current) inputRef.current.focus();
      });
      return () => cancelAnimationFrame(frame);
    }
    const el = target === 'filter' ? filterRef.current : target === 'trigger' ? buttonRef.current : null;
    if (el && document.activeElement !== el) el.focus({ preventScroll: true });
  }, [open, searching, pos, freeText]);

  useLayoutEffect(() => {
    if (sdk || !open || focusedIndex < 0 || !menuRef.current) return;
    const el = menuRef.current.querySelectorAll<HTMLElement>('.dropdown-option:not(.dropdown-no-results)')[focusedIndex];
    el?.scrollIntoView?.({ block: 'nearest' });
  }, [focusedIndex, open, pos, options]);

  function hideMenu() {
    setAnchor(null);
    if (host) setFilter('');
    highlightAt(-1);
    typeahead.current = { prefix: '', until: 0 };
    host?.onClose?.();
  }

  function restoreKeyboardHolder(): boolean {
    const field = keyboardHolderRef.current;
    keyboardHolderRef.current = null;
    return host?.returnKeyboard(field, menuRef.current) ?? false;
  }

  function closeDropdown(): void {
    if (!open) return;
    hideMenu();
    restoreKeyboardHolder();
  }

  function choose(option: DropdownOption, index: number, fromKeyboard: boolean): boolean {
    if (option.disabled) return false;
    if (sdk) {
      hideMenu();
      buttonRef.current?.focus({ preventScroll: true });
      if (index !== selectedIndex) onChange(option.value, index);
      return true;
    }
    if (freeText) commitDraft(option.value);
    else onChange(option.value);
    hideMenu();
    const restored = restoreKeyboardHolder();
    inputRef.current?.blur();
    if (fromKeyboard && !restored && (host?.restoreFocusOnSelect ?? true)) buttonRef.current?.focus();
    return true;
  }

  function selectFocusedAndClose(): boolean {
    const focused = filtered[focusedIndex];
    if (focused) return choose(focused, focusedIndex, true);
    if (freeText && draftRef.current.trim()) {
      commitDraft();
      closeDropdown();
      inputRef.current?.blur();
      return true;
    }
    return false;
  }

  function showMenu() {
    const target = sdk?.mount ?? ref.current;
    if (!target || disabled) return;
    setAnchor(target);
    host?.onOpen?.();
    onSearch?.(query.value);
  }

  function openDropdown(at?: number) {
    if (open || disabled || (sdk && !buttonRef.current?.isConnected)) return;
    showMenu();
    keyboardHolderRef.current = host?.holdKeyboard() ?? null;
    if (sdk) buttonRef.current?.focus({ preventScroll: true });
    if (!query.value) highlightAt(at ?? defaultHighlight(options));
  }

  useLayoutEffect(() => {
    if (!sdk) return;
    sdk.mount.dataset.state = open ? 'open' : 'closed';
    sdk.controls.current = { open: openDropdown, close: closeDropdown };
    return () => { sdk.controls.current = null; };
  });

  function prefixSearch(key: string): void {
    const now = performance.now();
    const ch = key.toLocaleLowerCase();
    const prior = typeahead.current;
    const held = now < prior.until ? prior.prefix : '';
    const start = open ? focusedIndex : selectedIndex;
    function match(prefix: string) {
      const order = prefix === ch ? 1 : 0;
      for (let step = order; step < options.length + order; step++) {
        const index = (Math.max(-1, start) + step + options.length) % options.length;
        const item = options[index];
        if (!item.disabled && item.label.toLocaleLowerCase().startsWith(prefix)) return index;
      }
      return -1;
    }
    let prefix = held + ch;
    let found = match(prefix);
    if (found < 0 && held) found = match(prefix = ch);
    typeahead.current = { prefix, until: now + 500 };
    if (found < 0) return;
    if (open) highlightAt(found);
    else openDropdown(found);
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (disabled || e.isComposing) return;
    switch (e.key) {
      case 'Escape':
        if (sdk && !open) return;
        if (sdk) {
          e.preventDefault();
          e.stopPropagation();
          buttonRef.current?.focus();
        }
        if (freeText) setDraftValue(value ?? '');
        closeDropdown();
        inputRef.current?.blur();
        return;
      case 'Tab':
        if (!open || freeText) return;
        if (sdk) closeDropdown();
        else {
          e.preventDefault();
          e.stopPropagation();
          if (!selectFocusedAndClose()) closeDropdown();
        }
        return;
      case 'ArrowDown':
      case 'ArrowUp': {
        e.preventDefault();
        const step = e.key === 'ArrowDown' ? 1 : -1;
        if (!open) openDropdown(sdk && step === -1 ? nextEnabledIndex(options, options.length, -1) : undefined);
        else highlightAt(nextEnabledIndex(filtered, sdk && focusedIndex < 0 && step === -1 ? filtered.length : focusedIndex, step, !!sdk));
        return;
      }
      case 'Home':
      case 'End':
        if (sdk && open) {
          e.preventDefault();
          highlightAt(e.key === 'Home' ? nextEnabledIndex(filtered, -1, 1) : nextEnabledIndex(filtered, filtered.length, -1));
        }
        return;
      case 'Enter':
        e.preventDefault();
        if (!open) openDropdown();
        else selectFocusedAndClose();
        return;
      case ' ':
        if (!freeText && (sdk || !open)) {
          e.preventDefault();
          if (open) selectFocusedAndClose();
          else openDropdown();
          return;
        }
        break;
    }
    if (sdk) {
      if (isTypeaheadKey(e)) {
        e.preventDefault();
        prefixSearch(e.key);
      }
    } else if (!freeText && listFilter.handleKeyDown(e) && !open) openDropdown();
  }

  const Filter = host?.Filter;
  const searchStatus = host?.searchStatus;
  const contents = (
    <>
      {freeText ? (
        <div class="dropdown-input-wrap">
          <input ref={inputRef} type="text" class="dropdown-input" value={draft} disabled={disabled} placeholder={placeholder}
            onFocus={() => { if (!disabled) { setFilter(''); showMenu(); } }}
            onBlur={() => commitDraft()}
            onInput={e => {
              const v = e.currentTarget.value;
              setDraftValue(v);
              setFilter(v);
              highlightAt(-1);
              if (!open) showMenu();
            }}
            onKeyDown={handleKeyDown}
          />
          <DropdownChevron open={open} onClick={() => { if (open) closeDropdown(); else showMenu(); }} />
        </div>
      ) : (
        <button ref={buttonRef} type="button" class={sdk ? 'dropdown-trigger lucidos-select-trigger' : 'dropdown-trigger'} id={id} role={sdk?.triggerRole}
          disabled={disabled} aria-label={ariaLabel} aria-labelledby={ariaLabelledBy}
          aria-haspopup="listbox" aria-expanded={open}
          aria-controls={sdk && open ? listboxId : undefined}
          aria-activedescendant={sdk && open && focusedIndex >= 0 ? optionId(focusedIndex) : undefined}
          aria-required={sdk?.required || undefined} aria-invalid={sdk?.invalid || undefined}
          onMouseDown={host ? keepFocusOnPress : undefined}
          onClick={() => { if (open) closeDropdown(); else openDropdown(); }}
          onKeyDown={handleKeyDown}
        >
          <span class="dropdown-sizer">
            <span class={[
              sdk && 'lucidos-select-label', showPlaceholder && 'dropdown-placeholder',
              sdk && showPlaceholder && 'lucidos-select-placeholder',
            ].filter(Boolean).join(' ') || undefined}>{showPlaceholder ? placeholder : selected?.label ?? placeholder ?? (sdk ? '' : value)}</span>
            {options.map((o, i) => <span key={i} aria-hidden="true">{o.label}</span>)}
          </span>
          <DropdownChevron open={open} className={sdk ? 'lucidos-select-chevron' : undefined} decorative={sdk ? true : undefined} />
        </button>
      )}
      <Panel open={open} close={closeDropdown} anchor={anchor} trigger={buttonRef.current} panelRef={menuRef}
        style={dropdownPanelStyle(anchor?.getBoundingClientRect().width ?? null, pos)} listboxId={listboxId}>
        {Filter && !freeText && (onSearch || listFilter.visible) && (
          <div class="dropdown-filter-bar">
            <Filter inputRef={filterRef} value={filter} onInput={e => setFilter(e.currentTarget.value)} onKeyDown={handleKeyDown} />
          </div>
        )}
        {searchStatus !== null && (searchStatus || !filtered.length) && (
          <div class="dropdown-option dropdown-no-results" role={onSearch ? 'status' : undefined}>{searchStatus ?? 'No matches'}</div>
        )}
        {filtered.map((o, i) => {
          const committed = sdk ? i === selectedIndex : selected === o;
          return <div key={i} id={sdk ? optionId(i) : undefined} role={sdk ? 'option' : undefined}
            aria-selected={sdk ? committed : undefined} aria-disabled={sdk && o.disabled ? true : undefined}
            data-value={sdk ? o.value : undefined} data-index={sdk ? i : undefined}
            class={[
              'dropdown-option', sdk && 'lucidos-select-option', sdk && o.disabled && 'disabled',
              (host?.markCurrent ?? true) && committed && 'active', i === focusedIndex && 'focused',
              !sdk && o.disabled && !o.danger && 'dropdown-option-header', o.danger && 'dropdown-option-danger',
            ].filter(Boolean).join(' ')}
            onMouseDown={keepFocusOnPress} onClick={() => choose(o, i, false)}
          >
            <div class="dropdown-option-label">{o.label}</div>
            {o.description !== undefined && <div class="dropdown-option-description">{o.description}</div>}
          </div>;
        })}
      </Panel>
    </>
  );
  return sdk ? contents : <div class={className} ref={ref}>{contents}</div>;
}
