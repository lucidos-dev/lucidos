

function onlyMovesWithinThisDocument(href: string): boolean {
  if (!href.includes('#')) return false;
  const here = new URL(window.location.href);
  const next = new URL(href, here);
  next.hash = '';
  here.hash = '';
  return next.href === here.href;
}

export function replaceDocument(href: string): void {
  window.location.replace(href);
}

export function loadFreshDocument(href: string): void {
  if (!onlyMovesWithinThisDocument(href)) {
    replaceDocument(href);
    return;
  }
  window.history.replaceState({}, '', href);
  window.location.reload();
}

export interface ClickModifiers {
  button?: number;
  metaKey?: boolean;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
  defaultPrevented?: boolean;
}

export function isPlainClick(e: ClickModifiers): boolean {
  if (e.defaultPrevented) return false;
  if (e.button !== undefined && e.button !== 0) return false;
  return !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
}

export function replaceOnPlainClick(href: string, before?: () => void) {
  return (e: MouseEvent): void => {
    before?.();
    if (!isPlainClick(e)) return;
    e.preventDefault();
    replaceDocument(href);
  };
}
