import { DropdownCore, type DropdownFilterProps, type DropdownOption, type DropdownPanelProps } from '@lucidos/dropdown-core';
import { DropdownChevron } from './dropdownPresentation';
import { useHidePanelWebviewWhile } from '../../hooks/useHidePanelWebviewWhile';
import { Overlay } from './Overlay';
import { SearchField } from './SearchField';
import { SkeletonProvider, SkText } from './Skeleton';
import { filterListItems } from './useListFilter';
import { protectedClassFrom } from './protectedSurface';
import { isTouchLayout, keyboardHolder, returnKeyboard } from './keyboardHandoff';

export { DropdownChevron, dropdownPanelStyle } from './dropdownPresentation';
export { openMenuFocusTarget, type DropdownOption } from '@lucidos/dropdown-core';

interface DropdownProps {
  options: DropdownOption[];
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
  placeholder?: string;
  class?: string;
  freeText?: boolean;
  restoreFocusOnSelect?: boolean;
  markCurrent?: boolean;
  onOpen?: () => void;
  onClose?: () => void;
  onSearch?: (query: string) => void;
  searchStatus?: string | null;
  ariaLabel?: string;
}

export function filterDropdownOptions(options: DropdownOption[], query: string): DropdownOption[] {
  return filterListItems(options, query);
}

export function dropdownMenuClass(trigger: { closest(selector: string): unknown } | null): string {
  const base = trigger?.closest('.form-group') ? 'surface-box dropdown-menu dropdown-menu-field' : 'surface-box dropdown-menu';
  return base + protectedClassFrom(trigger);
}

function DropdownFilter(props: DropdownFilterProps) {
  return <SearchField {...props} inputClass="dropdown-filter" placeholder="Filter…" />;
}

function DropdownOverlay({ open, anchor, close, panelRef, style, children }: DropdownPanelProps) {
  useHidePanelWebviewWhile(open);
  function closeDropdown(): void {
    close();
  }
  return <Overlay
    open={open}
    onClose={closeDropdown}
    anchor={anchor}
    backdrop={false}
    portal
    panelClass={dropdownMenuClass(anchor)}
    panelRef={panelRef}
    panelStyle={style}
  >{children}</Overlay>;
}

export function Dropdown({ class: className, freeText, restoreFocusOnSelect, markCurrent, onOpen, onClose,
  onSearch, searchStatus, ...props }: DropdownProps) {
  return <DropdownCore {...props} class={className ? `dropdown ${className}` : 'dropdown'} Panel={DropdownOverlay}
    policy={{ kind: 'host', Filter: DropdownFilter, isTouch: isTouchLayout, holdKeyboard: keyboardHolder,
      returnKeyboard, freeText, restoreFocusOnSelect, markCurrent, onOpen, onClose, onSearch, searchStatus }} />;
}

export function DropdownSkeleton({ w }: { w: string }) {
  return (
    <SkeletonProvider>
      <span class="dropdown-trigger dropdown-skeleton" aria-hidden="true">
        <SkText w={w} />
        <DropdownChevron open={false} />
      </span>
    </SkeletonProvider>
  );
}
