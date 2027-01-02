import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import { connectionNoticeStatus, visibleWorkspaceName } from '../../store/store';
import { notificationsMenuUnreadTotal, refreshOtherWorkspacesUnread } from '../../store/actions/app-badge';
import { connectionNotice, connectionNoticeSentence, connectionPhrase } from '../../utils/connectionNotice';
import { createMenuTapGuard } from '../../utils/menuTapGuard';
import { Overlay } from '../shared/Overlay';
import { nextMenuIndex } from '../shared/OverflowMenu';
import { LucidosMarkIcon } from '../shared/icons';
import { BrandBadge, UnreadBrandBadge, brandBadgeLabel, brandTooltipRows, unreadBadgeLabel } from './BrandBadge';
import { buildTimerIsLive } from '../../store/actions/backgroundActivity';
import { liveActivityRows } from '../../store/actions/activityRows';
import { lazyComponent } from '../../utils/lazyComponent';
import { usePendingOpen } from '../../hooks/usePendingOpen';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { displayBinding, tooltipWithShortcut } from '../../store/actions/keybindings';
import { isMobile } from '../../utils/viewport';
import { revealThreadPane } from '../../store/actions/pane';
import { focusIntoPane } from './paneFocus';
import { pageSetup } from '../../store/workspaceState';
import { pageInterval } from '../../store/workspaceRun';

const BrandMenuRows = lazyComponent(() => import('./BrandMenuRows').then((m) => m.BrandMenuRows));
pageSetup(() => prefetchWhenIdle(BrandMenuRows));

export const MENU_NAME = 'Lucidos menu';
const BRAND_TOGGLE_ROLE = 'brand-menu-toggle';

export function openBrandMenu(): void {
  if (isMobile()) return;
  const button = document.querySelector<HTMLButtonElement>(`.pane-header-brand [data-role="${BRAND_TOGGLE_ROLE}"]`);
  if (!button || document.querySelector('.brand-menu')) return;
  revealThreadPane();
  requestAnimationFrame(() => {
    if (!button.isConnected) return;
    focusIntoPane(button);
    button.click();
  });
}

const MENU_ITEM_SELECTOR = '[role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"]';

function LucidosMenu({ open, openedViaKeyboard, onClose, anchor, actionsInRow, homeInRow }: {
  open: boolean;
  openedViaKeyboard: boolean;
  onClose: () => void;
  anchor: HTMLElement | null;
  actionsInRow: boolean;
  homeInRow: boolean;
}) {
  const tapGuard = useMemo(createMenuTapGuard, []);
  const panelRef = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    if (!open || !openedViaKeyboard) return;
    const panel = panelRef.current;
    if (!panel || panel.contains(document.activeElement)) return;
    panel.querySelector<HTMLElement>(MENU_ITEM_SELECTOR)?.focus({ preventScroll: true });
  }, [open, openedViaKeyboard]);

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp' && e.key !== 'Home' && e.key !== 'End') return;
    const panel = panelRef.current;
    if (!panel) return;
    const items = Array.from(panel.querySelectorAll<HTMLElement>(MENU_ITEM_SELECTOR));
    if (items.length === 0) return;
    e.preventDefault();
    const current = items.indexOf(document.activeElement as HTMLElement);
    items[nextMenuIndex(current, items.length, e.key)]?.focus({ preventScroll: true });
  };

  return (
    <>
      <Overlay
        open={open}
        onClose={onClose}
        anchor={anchor}
        backdrop={false}
        portal
        panelRef={panelRef}
        panelClass="surface-box surface-raised brand-menu"
        panelRole="menu"
        panelProps={{ 'aria-label': MENU_NAME, onKeyDown, ...tapGuard }}
      >
        <BrandMenuRows onClose={onClose} actionsInRow={actionsInRow} homeInRow={homeInRow} />
      </Overlay>
    </>
  );
}

export function BrandMenuButton({ placement = 'cluster' }: { placement?: 'cluster' | 'brand' | 'row' }) {
  const [anchor, setAnchor] = useState<HTMLElement | null>(null);
  const [open, setOpen] = useState(false);
  const [openedViaKeyboard, setOpenedViaKeyboard] = useState(false);
  const pendingOpen = usePendingOpen();
  const status = connectionNoticeStatus.value;
  const inRow = placement === 'row';
  const onDesktop = placement === 'brand';
  const workspace = visibleWorkspaceName.value;
  const sentence = connectionNoticeSentence(status, workspace, 'short');
  const unreadCount = notificationsMenuUnreadTotal.value;
  const [now, setNow] = useState(() => Date.now());
  const ticking = onDesktop && buildTimerIsLive();
  useEffect(() => {
    if (!ticking) return;
    const timer = pageInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [ticking]);
  const activity = liveActivityRows(ticking ? now : Date.now());
  const label = [
    MENU_NAME,
    unreadBadgeLabel(unreadCount),
    brandBadgeLabel(activity),
    inRow ? null : (sentence ?? connectionPhrase(status, workspace)),
  ].filter(Boolean).join(' · ');
  const menuTooltip = onDesktop ? tooltipWithShortcut(MENU_NAME, 'openBrandMenu') : MENU_NAME;
  const tooltipRows = onDesktop
    ? brandTooltipRows(unreadCount, activity, connectionNotice(status, workspace, 'short'))
    : [];
  if (tooltipRows.length > 0) {
    tooltipRows.push({ label: 'Shortcut', value: displayBinding('openBrandMenu') });
  }

  return (
    <>
      <span class="brand-mark-slot">
        <button
          ref={setAnchor}
          type="button"
          class={inRow ? 'icon-btn header-icon brand-mark-row' : `brand-mark${open ? ' is-open' : ''}`}
          data-role={BRAND_TOGGLE_ROLE}
          data-conn={inRow ? undefined : status}
          onClick={(e) => {
            if (open) { setOpen(false); return; }
            if (pendingOpen.takeBack()) return;
            const keyboard = e.detail === 0;
            void refreshOtherWorkspacesUnread();
            pendingOpen.open(BrandMenuRows, () => {
              setOpenedViaKeyboard(keyboard);
              setOpen(true);
            }, e.currentTarget);
          }}
          aria-haspopup="menu"
          aria-expanded={open}
          aria-label={label}
          data-tooltip={onDesktop && tooltipRows.length === 0 ? menuTooltip : undefined}
          data-tooltip-title={tooltipRows.length > 0 ? MENU_NAME : undefined}
          data-tooltip-rows={tooltipRows.length > 0 ? JSON.stringify(tooltipRows) : undefined}
        >
          {inRow ? <LucidosMarkIcon /> : <span class="brand-mark-glyph"><LucidosMarkIcon /></span>}
        </button>
        <BrandBadge />
        <UnreadBrandBadge />
      </span>

      <LucidosMenu
        open={open}
        openedViaKeyboard={openedViaKeyboard}
        onClose={() => setOpen(false)}
        anchor={anchor}
        actionsInRow={onDesktop}
        homeInRow={!inRow}
      />
    </>
  );
}
