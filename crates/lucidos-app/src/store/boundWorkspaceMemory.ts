import { HOME_WORKSPACE_ID } from '../utils/basePath';
import { homeStorageKey } from '../utils/workspaceStorage';

const BOUND_WORKSPACE_KEY = 'lucidos-bound-workspace';

export function rememberBoundWorkspace(route: string): void {
  try {
    if (route === HOME_WORKSPACE_ID) sessionStorage.removeItem(homeStorageKey(BOUND_WORKSPACE_KEY));
    else sessionStorage.setItem(homeStorageKey(BOUND_WORKSPACE_KEY), route);
  } catch {
  }
}

export function forgetBoundWorkspace(): void {
  if (HOME_WORKSPACE_ID !== null) rememberBoundWorkspace(HOME_WORKSPACE_ID);
}

export function rememberedBoundWorkspace(): string | null {
  try {
    return sessionStorage.getItem(homeStorageKey(BOUND_WORKSPACE_KEY));
  } catch {
    return null;
  }
}
