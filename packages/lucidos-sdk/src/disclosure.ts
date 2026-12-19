import { createDisclosureRoll } from './disclosureRoll';
import { isReducedMotion } from './motion';
import { forceStyle } from './_forcedStyle';
import { scopeOf } from './_shadowScope';

export interface DisclosureCreateOptions {
  trigger: HTMLButtonElement;
  panel: HTMLElement;
  content?: HTMLElement;
  open?: boolean;
}

export interface DisclosureTransitionOptions {
  instant?: boolean;
}

export interface DisclosureInstance {
  readonly trigger: HTMLButtonElement;
  readonly panel: HTMLElement;
  readonly open: boolean;
  setOpen(open: boolean, options?: DisclosureTransitionOptions): void;
  toggle(options?: DisclosureTransitionOptions): void;
  destroy(): void;
}

const mounted = new WeakMap<HTMLButtonElement, DisclosureInstance>();
const opened = new WeakMap<DisclosureInstance, Set<() => void>>();
let nextPanelId = 0;

function preserve(element: HTMLElement, names: string[]) {
  const attrs = names.map(name => [name, element.getAttribute(name)] as const);
  return () => {
    for (const [name, value] of attrs) {
      if (value === null) element.removeAttribute(name);
      else element.setAttribute(name, value);
    }
  };
}

function create({ trigger, panel, content,
  open = trigger.getAttribute('aria-expanded') !== 'false' && !panel.hidden }: DisclosureCreateOptions): DisclosureInstance {
  if (mounted.has(trigger)) throw new Error('This Disclosure trigger is already bound');
  const candidate = content ?? panel.querySelector<HTMLElement>(':scope > .disclosure-body');
  if (!candidate || candidate === panel || !panel.contains(candidate) || panel.contains(trigger)) {
    throw new TypeError('Disclosure needs a trigger outside its panel and a content element inside the panel');
  }
  const body = candidate;
  const restoreClosed = panel.hidden || panel.hasAttribute('inert');
  const restoreTrigger = preserve(trigger, ['type', 'aria-controls', 'aria-expanded']);
  const restorePanel = preserve(panel, ['id', 'hidden', 'inert']);
  const classes = [[trigger, 'disclosure-trigger'], [panel, 'disclosure'], [body, 'disclosure-body']] as const;
  const addedClasses = classes.filter(([element, name]) => !element.classList.contains(name));
  for (const [element, name] of addedClasses) element.classList.add(name);
  if (!panel.id) {
    let id: string;
    do { id = `lucidos-disclosure-${++nextPanelId}`; } while (panel.ownerDocument.getElementById(id));
    panel.id = id;
  }
  trigger.type = 'button';
  trigger.setAttribute('aria-controls', panel.id);
  const chevron = trigger.querySelector<HTMLElement>('.disclosure-chevron');
  const restoreChevron = chevron && preserve(chevron, ['data-open', 'aria-hidden']);
  chevron?.setAttribute('aria-hidden', 'true');
  const roll = createDisclosureRoll({ durationScale: 1, isReducedMotion });
  let alive = true;
  const listeners = new Set<() => void>();
  let releaseCollapse: (() => void) | null = null;

  function setHidden(hidden: boolean) {
    panel.hidden = hidden;
    if (hidden) releaseCollapse ??= forceStyle(panel, { display: 'none' });
    else showPanel();
  }

  function showPanel() {
    releaseCollapse?.();
    releaseCollapse = null;
  }

  function syncTrigger() {
    trigger.setAttribute('aria-expanded', String(open));
    chevron?.setAttribute('data-open', String(open));
  }
  function setOpen(next: boolean, { instant }: DisclosureTransitionOptions = {}) {
    if (!alive || next === open) return;
    open = next;
    syncTrigger();
    if (open) setHidden(false);
    else if (panel.contains(scopeOf(panel).activeElement)) trigger.focus({ preventScroll: true });
    panel.toggleAttribute('inert', !open);
    roll.transition(panel, body, { open, instant, onSettled: () => setHidden(!open) });
    if (open) for (const listener of listeners) listener();
  }
  const onClick = () => setOpen(!open);
  trigger.addEventListener('click', onClick);
  syncTrigger();
  setHidden(!open);
  panel.toggleAttribute('inert', !open);

  const instance: DisclosureInstance = {
    trigger, panel, get open() { return open; }, setOpen, toggle: options => setOpen(!open, options),
    destroy() {
      if (!alive) return;
      alive = false;
      roll.cancel();
      panel.classList.remove('is-rolling');
      trigger.removeEventListener('click', onClick);
      if (restoreClosed && panel.contains(scopeOf(panel).activeElement)) trigger.focus({ preventScroll: true });
      for (const [element, name] of addedClasses) element.classList.remove(name);
      restoreChevron?.();
      showPanel();
      restorePanel();
      restoreTrigger();
      mounted.delete(trigger);
      opened.delete(instance);
      listeners.clear();
    },
  };
  mounted.set(trigger, instance);
  opened.set(instance, listeners);
  return instance;
}

function group(disclosures: Iterable<DisclosureInstance>): () => void {
  const members = [...new Set(disclosures)];
  const initial = members.find(member => member.open);
  const subscriptions = members.flatMap(member => {
    const listeners = opened.get(member);
    if (!listeners) return [];
    const closeOthers = () => {
      for (const other of members) if (other !== member) other.setOpen(false);
    };
    listeners.add(closeOthers);
    if (initial && member !== initial) member.setOpen(false, { instant: true });
    return [() => listeners.delete(closeOthers)];
  });
  return () => subscriptions.forEach(unsubscribe => unsubscribe());
}

export const Disclosure = { create, group };

export function enhanceDisclosures(root: ParentNode = document): DisclosureInstance[] {
  const marker = '[data-lucidos-disclosure]';
  const containers = [...(root instanceof HTMLElement && root.matches(marker) ? [root] : []),
    ...root.querySelectorAll<HTMLElement>(marker)];
  return containers.flatMap(container => {
    if (!container.isConnected) return [];
    function owned<T extends HTMLElement>(selector: string) {
      return [...container.querySelectorAll<T>(selector)].find(node => node.closest(marker) === container);
    }
    const trigger = owned<HTMLButtonElement>('button.disclosure-trigger');
    const panel = owned<HTMLElement>('.disclosure');
    if (!trigger || !panel || mounted.has(trigger) || !panel.querySelector(':scope > .disclosure-body')) return [];
    return [create({ trigger, panel })];
  });
}
