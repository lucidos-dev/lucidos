import { pageOwned } from './workspaceState';

const unsaved = pageOwned(new Set<object>());

export function holdUnsavedEdit(): () => void {
  const edit = {};
  unsaved.add(edit);
  return () => { unsaved.delete(edit); };
}

export function hasUnsavedEdit(): boolean {
  return unsaved.size > 0;
}
