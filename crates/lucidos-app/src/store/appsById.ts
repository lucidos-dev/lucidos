import { workspaceSignal } from './workspaceState';

import type { App, Loadable } from './types';

export const appsById = workspaceSignal<ReadonlyMap<string, Loadable<App | null>>>(() => new Map());

export function appById(id: string): Loadable<App | null> {
  return appsById.value.get(id) ?? { status: 'not-loaded' };
}
