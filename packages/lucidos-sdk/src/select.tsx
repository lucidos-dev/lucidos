import { render } from 'preact';
import { createPortal } from 'preact/compat';
import { useLayoutEffect, useRef } from 'preact/hooks';
import { dropdownPanelStyle } from '../../../crates/lucidos-app/src/components/shared/dropdownPresentation';
import { ANCHOR_GAP } from '../../../crates/lucidos-app/src/hooks/anchorGap';
import { isOutsidePointerTarget, naturalPanelHeight, useDismissOnOutside } from '../../../crates/lucidos-app/src/hooks/useAnchoredPopover';
import { pushOverlay, removeOverlay, topPanelOverlay } from '../../../crates/lucidos-app/src/store/overlayStack';
import { readableVisualViewport } from '../../../crates/lucidos-app/src/utils/dom';
import { clampWithin } from './geometry';
import { DropdownCore, type DropdownControls, type DropdownPanelProps } from './DropdownCore';
import { installLocalOverlayEscape } from './_localOverlayEscape';
import { forceStyle } from './_forcedStyle';
import { composedHosts, scopeOf } from './_shadowScope';
import { assertArray } from './_validate';

export interface SelectOption {
  value: string;
  label: string;
  disabled?: boolean;
}

export interface SelectCreateOptions {
  options: SelectOption[];
  value?: string;
  placeholder?: string;
  disabled?: boolean;
  className?: string;
  ariaLabel?: string;
  ariaLabelledBy?: string;
  id?: string;
  onChange?: (value: string, option: SelectOption | undefined) => void;
}

export interface SelectInstance {
  readonly element: HTMLElement;
  getValue(): string | undefined;
  setValue(value: string | undefined): void;
  setOptions(options: SelectOption[]): void;
  setDisabled(disabled: boolean): void;
  open(): void;
  close(): void;
  destroy(): void;
}

let idSequence = 0;
function uniqueId(kind: string): string {
  let id: string;
  do { id = `lucidos-${kind}-${++idSequence}`; } while (document.getElementById(id));
  return id;
}

const CLAMP_MARGIN = 8;
const PROBE_DISTANCE = 100;
const positioningNodes = new Set<Node>();
const isPositioningWrite = (target: Node) => [...positioningNodes].some(node => node.contains(target));
const screenCoordinates = { x: 0, y: 0, scaleX: 1, scaleY: 1 };

function fixedCoordinates(probe: HTMLElement) {
  const first = probe.getBoundingClientRect();
  probe.style.top = probe.style.left = `${PROBE_DISTANCE}px`;
  const second = probe.getBoundingClientRect();
  probe.style.top = probe.style.left = '0px';
  return { x: first.left, y: first.top,
    scaleX: (second.left - first.left) / PROBE_DISTANCE || 1,
    scaleY: (second.top - first.top) / PROBE_DISTANCE || 1 };
}

function placeMenu(menu: HTMLDivElement, trigger: HTMLButtonElement, dialog: HTMLDialogElement | null, probe: HTMLElement | null) {
  const { x, y, scaleX, scaleY } = probe ? fixedCoordinates(probe) : screenCoordinates;
  const shifted = x !== 0 || y !== 0 || scaleX !== 1 || scaleY !== 1;
  const bounds = shifted ? dialog?.getBoundingClientRect() : null;
  const viewport = readableVisualViewport();
  const viewLeft = viewport?.offsetLeft ?? 0;
  const viewTop = viewport?.offsetTop ?? 0;
  const leftEdge = Math.max(viewLeft, bounds?.left ?? -Infinity);
  const rightEdge = Math.min(viewLeft + (viewport?.width ?? window.innerWidth), bounds?.right ?? Infinity);
  const topEdge = Math.max(viewTop, bounds?.top ?? -Infinity);
  const bottomEdge = Math.min(viewTop + (viewport?.height ?? window.innerHeight), bounds?.bottom ?? Infinity);
  const rect = trigger.getBoundingClientRect();
  const width = Math.max(0, rightEdge - leftEdge - 2 * CLAMP_MARGIN) / scaleX;
  const minWidth = Math.min(width, rect.width / scaleX);
  menu.style.maxWidth = '';
  const sharedMaxWidth = getComputedStyle(menu).maxWidth;
  menu.style.maxWidth = sharedMaxWidth && sharedMaxWidth !== 'none' ? `min(${sharedMaxWidth}, ${width}px)` : `${width}px`;
  menu.style.minWidth = `${minWidth}px`;
  const natural = naturalPanelHeight(menu) * scaleY;
  const belowStart = Math.max(topEdge + CLAMP_MARGIN, rect.bottom + ANCHOR_GAP);
  const aboveEnd = Math.min(bottomEdge - CLAMP_MARGIN, rect.top - ANCHOR_GAP);
  const below = bottomEdge - CLAMP_MARGIN - belowStart;
  const above = aboveEnd - (topEdge + CLAMP_MARGIN);
  const placeBelow = natural <= below || below >= above;
  const room = Math.max(0, placeBelow ? below : above);
  const wantedTop = placeBelow ? belowStart : aboveEnd - Math.min(natural, room);
  const top = clampWithin(wantedTop, Math.min(natural, room), topEdge, bottomEdge, CLAMP_MARGIN);
  const left = clampWithin(rect.left, menu.getBoundingClientRect().width, leftEdge, rightEdge, CLAMP_MARGIN);
  const { '--anchor-room': anchorRoom, ...style } = dropdownPanelStyle(minWidth, {
    top: (top - y) / scaleY, left: (left - x) / scaleX, maxHeight: room / scaleY,
  });
  Object.assign(menu.style, style, { visibility: '' });
  menu.style.setProperty('--anchor-room', String(anchorRoom));
}

function scrollToHighlight(menu: HTMLDivElement) {
  const focused = menu.querySelector<HTMLElement>('.dropdown-option.focused');
  if (!focused) return;
  const place = menu.getBoundingClientRect();
  const row = focused.getBoundingClientRect();
  const scale = place.height / menu.offsetHeight || 1;
  if (row.top < place.top) menu.scrollTop -= (place.top - row.top) / scale;
  else if (row.bottom > place.bottom) menu.scrollTop += (row.bottom - place.bottom) / scale;
}

type OpenPanelProps = Omit<DropdownPanelProps, 'open' | 'trigger'> & {
  trigger: HTMLButtonElement;
  dialog: HTMLDialogElement | null;
};

function OpenSelectPanel({ anchor, close, panelRef, listboxId, trigger, dialog, children }: OpenPanelProps) {
  const closeRef = useRef(close);
  closeRef.current = close;
  const reposition = useRef<(() => void) | null>(null);
  const isTop = () => topPanelOverlay()?.id === listboxId;
  useLayoutEffect(() => {
    const menu = panelRef.current!;
    let probe: HTMLElement | null = null;
    if (menu.showPopover) menu.showPopover();
    else if (dialog) {
      probe = document.createElement('span');
      probe.style.cssText = 'position:fixed;left:0;top:0;width:0;height:0;visibility:hidden;pointer-events:none';
      dialog.append(probe);
    }
    positioningNodes.add(menu);
    if (probe) positioningNodes.add(probe);

    pushOverlay({ id: listboxId, hasPanel: true, dismiss: () => {
      closeRef.current();
      trigger.focus({ preventScroll: true });
    } });
    function releaseMenu() {
      removeOverlay(listboxId);
      closeRef.current();
    }
    function blockOutsidePress(event: PointerEvent) {
      if (isTop() && isOutsidePointerTarget(event.target as Node, menu, anchor)) {
        event.preventDefault();
        event.stopPropagation();
      }
    }
    const doc = trigger.ownerDocument;
    function onFocusIn(event: FocusEvent) {
      const target = event.composedPath()[0];
      const focusedModal = target instanceof Element && modalDialogOf(target);
      if (focusedModal && focusedModal !== dialog) releaseMenu();
    }
    doc.addEventListener('pointerdown', blockOutsidePress, true);
    doc.addEventListener('focusin', onFocusIn, true);
    dialog?.addEventListener('close', releaseMenu);
    function triggerGone() {
      if (!trigger.isConnected || getComputedStyle(trigger).visibility === 'hidden') return true;
      const hosts = composedHosts(trigger);
      if (hosts.some(node => node.closest('[inert]'))) return true;
      if (trigger.checkVisibility) {
        if (!trigger.checkVisibility()) return true;
      } else {
        for (const host of hosts) {
          for (let node: Element | null = host; node; node = node.parentElement) {
            if (getComputedStyle(node).display === 'none') return true;
          }
        }
      }
      return dialog && (!dialog.open || !hosts.some(node => dialog.contains(node)));
    }
    const lifetime = new MutationObserver(records => {
      if (triggerGone()) releaseMenu();
      else if (records.some(({ target }) => !isPositioningWrite(target))) schedule();
    });
    lifetime.observe(doc.documentElement, { childList: true, subtree: true, characterData: true,
      attributes: true, attributeFilter: ['class', 'style', 'hidden', 'inert', 'open'] });

    const measure = () => placeMenu(menu, trigger, dialog, probe);
    reposition.current = measure;
    let frame: number | undefined;
    function schedule(e?: Event) {
      if (e?.type === 'scroll' && e.target instanceof Node && menu.contains(e.target)) return;
      frame ??= requestAnimationFrame(() => { frame = undefined; measure(); });
    }
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => schedule());
    observer?.observe(menu);
    observer?.observe(trigger);
    if (dialog) observer?.observe(dialog);
    const viewport = window.visualViewport;
    viewport?.addEventListener('resize', schedule);
    viewport?.addEventListener('scroll', schedule);
    window.addEventListener('resize', schedule);
    window.addEventListener('scroll', schedule, { capture: true, passive: true });
    return () => {
      reposition.current = null;
      if (frame !== undefined) cancelAnimationFrame(frame);
      observer?.disconnect();
      viewport?.removeEventListener('resize', schedule);
      viewport?.removeEventListener('scroll', schedule);
      window.removeEventListener('resize', schedule);
      window.removeEventListener('scroll', schedule, true);
      doc.removeEventListener('pointerdown', blockOutsidePress, true);
      doc.removeEventListener('focusin', onFocusIn, true);
      dialog?.removeEventListener('close', releaseMenu);
      lifetime.disconnect();
      removeOverlay(listboxId);
      positioningNodes.delete(menu);
      if (probe) positioningNodes.delete(probe);
      probe?.remove();
    };
  }, [anchor, dialog, listboxId, panelRef, trigger]);
  useDismissOnOutside(true, panelRef, anchor, close, isTop);

  useLayoutEffect(() => {
    reposition.current?.();
    if (panelRef.current) scrollToHighlight(panelRef.current);
  }, [children, panelRef]);

  return <div class="surface-box dropdown-menu lucidos-select-menu" data-sdk-select-menu="" id={listboxId} role="listbox" ref={panelRef}
    aria-label={trigger.getAttribute('aria-label') ?? undefined}
    aria-labelledby={trigger.getAttribute('aria-labelledby') ?? undefined}
    popover={typeof HTMLElement.prototype.showPopover === 'function' ? 'manual' : undefined}
    style={dropdownPanelStyle(0, null)}>{children}</div>;
}

function modalDialogOf(trigger: Element): HTMLDialogElement | null {
  for (const node of composedHosts(trigger)) {
    let dialog: HTMLDialogElement | null;
    try { dialog = node.closest('dialog:modal'); } catch { dialog = node.closest('dialog[open]'); }
    if (dialog) return dialog;
  }
  return null;
}

function SelectPanel({ open, trigger, ...panel }: DropdownPanelProps) {
  if (!open || !trigger?.isConnected) return null;
  const dialog = modalDialogOf(trigger);
  return createPortal(<OpenSelectPanel {...panel} dialog={dialog} trigger={trigger} />, dialog ?? document.body);
}

function nativeOptions(native: HTMLSelectElement): SelectOption[] {
  return Array.from(native.options, option => ({
    value: option.value, label: option.label, disabled: option.disabled || !!option.closest('optgroup')?.disabled,
  }));
}

const nativeMarker = 'select[data-lucidos-enhanced="true"]';
const nativeHiding = { display: 'block', position: 'absolute', width: '1px', height: '1px', 'clip-path': 'inset(50%)',
  opacity: '0', 'pointer-events': 'none' };
type NativeBinding = { element: HTMLElement; destroy(): void; reset(event: Event): void };
const nativeBindings = new WeakMap<Element, NativeBinding>();
const observedScopes = new WeakSet<Document | ShadowRoot>();

function bindNative(native: HTMLSelectElement, binding: NativeBinding) {
  nativeBindings.set(native, binding);
  const scope = scopeOf(native);
  if (observedScopes.has(scope)) return;
  observedScopes.add(scope);
  scope.addEventListener('reset', event => {
    if (!(event.target instanceof HTMLFormElement)) return;
    for (const field of event.target.elements) nativeBindings.get(field)?.reset(event);
  }, true);
  new MutationObserver(records => {
    for (const { removedNodes } of records) for (const node of removedNodes) {
      if (!(node instanceof Element) || node.isConnected) continue;
      for (const select of node.matches(nativeMarker) ? [node] : node.querySelectorAll(nativeMarker)) {
        const removed = nativeBindings.get(select);
        if (removed?.element.isConnected) removed.destroy();
      }
    }
  }).observe(scope, { childList: true, subtree: true });
}

function createSelect(opts: SelectCreateOptions, native?: HTMLSelectElement): SelectInstance {
  if (!opts || typeof opts !== 'object') throw new TypeError('Select.create requires an options object');
  assertArray('options.options', opts.options);

  const element = document.createElement('div');
  element.className = opts.className ? `lucidos-select ${opts.className}` : 'lucidos-select';
  const id = opts.id || uniqueId('select');
  const controls = { current: null as DropdownControls | null };
  const offEscape = installLocalOverlayEscape();
  let options = opts.options.slice();
  let value = opts.value;
  let selectedIndex: number | undefined;
  let disabled = !!opts.disabled;
  let invalid = false;
  let destroyed = false;
  let resetTimer: number | undefined;
  const labels = Array.from(native?.labels ?? []);
  const generatedIds = new Map<HTMLLabelElement, string>();
  for (const label of labels) {
    if (!label.id) {
      label.id = uniqueId('select-label');
      generatedIds.set(label, label.id);
    }
  }

  const nativeValue = () => native && native.selectedIndex >= 0 ? native.value : undefined;
  const getValue = () => native ? nativeValue() : value;
  const focusTrigger = () => element.querySelector('button')?.focus({ preventScroll: true });
  function draw() {
    if (destroyed) return;
    const ariaLabel = native?.getAttribute('aria-label') ?? opts.ariaLabel;
    const ariaLabelledBy = native?.getAttribute('aria-labelledby')?.trim() || opts.ariaLabelledBy
      || (ariaLabel?.trim() ? undefined : labels.map(label => label.id).join(' ') || undefined);
    render(<DropdownCore options={options} value={getValue()} disabled={disabled} placeholder={opts.placeholder}
      id={id} ariaLabel={ariaLabel} ariaLabelledBy={ariaLabelledBy} Panel={SelectPanel} onChange={onChange}
      policy={{ kind: 'select', triggerRole: 'combobox', mount: element, controls, required: native?.required, invalid,
        selectedIndex: native?.selectedIndex ?? selectedIndex }} />, element);
  }

  function onChange(next: string, index?: number) {
    const option = index === undefined ? undefined : options[index];
    updateValue(next, index);
    if (native) native.dispatchEvent(new Event('change', { bubbles: true }));
    opts.onChange?.(next, option);
  }

  function updateValue(next: string | undefined, index?: number) {
    if (destroyed) return;
    if (native) {
      if (index !== undefined || next === undefined) native.selectedIndex = index ?? -1;
      else native.value = next;
      if (native.validity.valid) invalid = false;
    } else {
      value = next;
      selectedIndex = index;
    }
    draw();
  }

  function syncNative() {
    if (!native || destroyed) return;
    disabled = native.matches(':disabled');
    if (disabled) controls.current?.close();
    if (native.validity.valid) invalid = false;
    options = nativeOptions(native);
    draw();
  }

  function onInvalid() {
    if (invalid) return;
    invalid = true;
    draw();
  }

  function onReset(event: Event) {
    if (event.target !== native?.form) return;
    clearTimeout(resetTimer);
    resetTimer = window.setTimeout(() => { if (!event.defaultPrevented) { invalid = false; syncNative(); } }, 0);
  }

  function onLabelClick(event: MouseEvent) {
    const target = event.target;
    if (event.defaultPrevented || !(target instanceof Element) || element.contains(target)
        || target.closest('a, button, input, select, textarea')) return;
    event.preventDefault();
    focusTrigger();
  }

  function destroy() {
    if (destroyed) return;
    destroyed = true;
    render(null, element);
    element.remove();
    releaseNative();
    offEscape();
  }

  let releaseNative = () => {};
  if (native) {
    const preserve = ['aria-hidden', 'tabindex', 'data-lucidos-enhanced'].map(name => [name, native.getAttribute(name)] as const);
    native.setAttribute('aria-hidden', 'true');
    native.tabIndex = -1;
    native.dataset.lucidosEnhanced = 'true';
    const restoreStyle = forceStyle(native, nativeHiding);
    element.slot = native.slot;
    native.after(element);
    labels.forEach(label => label.addEventListener('click', onLabelClick));
    native.addEventListener('change', syncNative);
    native.addEventListener('invalid', onInvalid);
    native.addEventListener('focus', focusTrigger);
    bindNative(native, { element, destroy, reset: onReset });
    const observer = new MutationObserver(syncNative);
    labels.forEach(label => observer.observe(label, { attributes: true, attributeFilter: ['id'] }));
    observer.observe(native, { attributes: true, attributeFilter: ['aria-label', 'aria-labelledby', 'required', 'disabled',
      'label', 'value', 'selected'], childList: true, subtree: true, characterData: true });
    for (let parent = native.parentElement; parent; parent = parent.parentElement) {
      if (parent instanceof HTMLFieldSetElement) observer.observe(parent, { attributes: true, attributeFilter: ['disabled'] });
    }
    releaseNative = () => {
      observer.disconnect();
      clearTimeout(resetTimer);
      nativeBindings.delete(native);
      native.removeEventListener('invalid', onInvalid);
      native.removeEventListener('change', syncNative);
      native.removeEventListener('focus', focusTrigger);
      labels.forEach(label => label.removeEventListener('click', onLabelClick));
      for (const [label, assigned] of generatedIds) if (label.id === assigned) label.removeAttribute('id');
      for (const [name, prior] of preserve) {
        if (prior === null) native.removeAttribute(name);
        else native.setAttribute(name, prior);
      }
      restoreStyle();
    };
  }
  draw();

  return {
    element, getValue, destroy,
    setValue(next) { updateValue(next); },
    setOptions(next) {
      if (destroyed) return;
      assertArray('options', next);
      if (native) {
        const prior = nativeValue();
        const priorIndex = native.selectedIndex;
        native.replaceChildren(...next.map(item => {
          const option = new Option(item.label, item.value);
          option.disabled = !!item.disabled;
          return option;
        }));
        native.selectedIndex = prior === undefined ? -1
          : next[priorIndex]?.value === prior ? priorIndex : next.findIndex(o => o.value === prior);
        syncNative();
      } else {
        options = next.slice();
        if (selectedIndex !== undefined && options[selectedIndex]?.value !== value) selectedIndex = undefined;
        draw();
      }
    },
    setDisabled(next) {
      if (destroyed) return;
      if (native) native.disabled = next;
      disabled = native ? native.matches(':disabled') : !!next;
      if (disabled) controls.current?.close();
      draw();
    },
    open() { controls.current?.open(); draw(); },
    close() { controls.current?.close(); draw(); },
  };
}

export const Select = { create: (options: SelectCreateOptions): SelectInstance => createSelect(options) };

export function enhanceSelects(root: ParentNode = document): SelectInstance[] {
  const selector = 'select.lucidos-select';
  const nodes = [...(root instanceof HTMLSelectElement && root.matches(selector) ? [root] : []),
    ...root.querySelectorAll<HTMLSelectElement>(selector)];
  return nodes.flatMap(native => !native.isConnected || native.dataset.lucidosEnhanced === 'true' || native.multiple || native.size > 1 ? []
    : [createSelect({ options: nativeOptions(native), disabled: native.matches(':disabled'), placeholder: native.dataset.placeholder }, native)]);
}
