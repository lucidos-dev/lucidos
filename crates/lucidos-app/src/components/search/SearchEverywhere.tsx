import { useState, useRef, useLayoutEffect, useCallback, useMemo } from 'preact/hooks';
import { searchEverywhereOpen, searchEverywhereAnchor, focusedPane } from '../../store/store';
import { lazyModule } from '../../utils/lazyComponent';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { Overlay } from '../shared/Overlay';
import { paneOfFocus, paneUnder, usePaneCentre } from '../../hooks/usePaneCentre';
import { CloseIcon, ClearIcon } from '../shared/icons';
import { SearchField } from '../shared/SearchField';
import type { SearchCategory } from '../../api/client';
import './SearchEverywhere.css';
import { pageSetup } from '../../store/workspaceState';

export const searchResults = lazyModule(() => import('./SearchResults'));
pageSetup(() => prefetchWhenIdle(searchResults));

export function SearchEverywhere() {
  const [query, setQuery] = useState('');
  const [category, setCategory] = useState<SearchCategory>('all');
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const keyHandler = useRef<((event: KeyboardEvent) => void) | null>(null);
  const [ready, setReady] = useState(searchResults.isLoaded);
  const isOpen = searchEverywhereOpen.value;
  const anchor = searchEverywhereAnchor.value;
  const focus = focusedPane.value;
  const pane = useMemo(
    () => (isOpen ? paneUnder(anchor) ?? paneOfFocus(focus) : undefined),
    [isOpen, anchor, focus],
  );
  const paneCentre = usePaneCentre(pane);

  const close = useCallback(() => {
    searchEverywhereOpen.value = false;
    setQuery('');
    setCategory('all');
    setSelectedKey(null);
  }, []);

  useLayoutEffect(() => {
    if (!isOpen) return;
    inputRef.current?.focus();
    if (ready) return;
    let current = true;
    void searchResults.preload().then(loaded => {
      if (!current) return;
      if (loaded) setReady(true);
      else close();
    });
    return () => { current = false; };
  }, [isOpen, ready, close]);

  const Results = ready ? searchResults.get().SearchResults : null;
  return (
    <Overlay
      open={isOpen}
      onClose={close}
      anchor={searchEverywhereAnchor.value}
      overlayClass="search-everywhere-overlay"
      panelClass="surface surface-raised surface-pane-centred search-everywhere-modal"
      panelStyle={paneCentre}
      panelRole="dialog"
      keepMounted
      hiddenClass="search-everywhere-hidden"
    >
        <div class="surface-head search-everywhere-header">
          <SearchField
            class="search-everywhere-field"
            inputRef={inputRef}
            inputClass="search-everywhere-input"
            placeholder="Search everywhere…"
            value={query}
            onInput={(e) => {
              setQuery(e.currentTarget.value);
              setSelectedKey(null);
            }}
            onKeyDown={e => {
              if (e.key === 'Escape') {
                e.preventDefault();
                close();
              } else keyHandler.current?.(e);
            }}
          >
            {query && (
              <button
                class="icon-btn search-field-clear"
                aria-label="Clear search"
                onClick={() => {
                  setQuery('');
                  setSelectedKey(null);
                  inputRef.current?.focus();
                }}
              >
                <ClearIcon />
              </button>
            )}
          </SearchField>
          <button
            class="icon-btn surface-close search-everywhere-close"
            aria-label="Close search"
            data-tooltip="Close search"
            onClick={close}
          >
            <CloseIcon />
          </button>
        </div>
        {Results && <Results {...{ query, category, setCategory, selectedKey, setSelectedKey, close, keyHandler }} />}
    </Overlay>
  );
}
