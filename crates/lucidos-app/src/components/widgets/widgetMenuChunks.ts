import { lazyComponent } from '../../utils/lazyComponent';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { pageSetup } from '../../store/workspaceState';

export const WidgetMenuItems = lazyComponent(() => import('./WidgetMenu').then((m) => m.WidgetMenuItems));
pageSetup(() => prefetchWhenIdle(WidgetMenuItems));
