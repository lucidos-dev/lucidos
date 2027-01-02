import { pageState } from './workspaceState';
import type * as DrawerOrderModule from '../components/drawer/drawerOrder';

type DrawerOrder = typeof DrawerOrderModule;

const drawerOrder = pageState<DrawerOrder | null>(null);

export function provideDrawerOrder(module: DrawerOrder): void {
  drawerOrder.current = module;
}

export function orderedVisibleThreadIds(): string[] {
  return drawerOrder.current?.orderedVisibleThreadIds() ?? [];
}

export function activeViewKey(): string {
  return drawerOrder.current?.activeViewKey() ?? 'none';
}

export function openListedThread(...args: Parameters<DrawerOrder['openListedThread']>): void {
  if (!drawerOrder.current) throw new Error('Cannot open a drawer row before the drawer is ready');
  drawerOrder.current.openListedThread(...args);
}
