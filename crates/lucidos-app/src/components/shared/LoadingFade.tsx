import type { ComponentChildren, VNode } from 'preact';
import { useLingeringFlag, useMinimumVisibleFlag } from '../../hooks/useDelayedLoading';
import { scaledDurationMs } from '../../store/store';

const SKELETON_FADE_MS = 200;
const SKELETON_FADE_SLACK_MS = 50;

export function LoadingFade({
  showSkeleton,
  skeleton,
  class: cls,
  as = 'div',
  children,
}: {
  showSkeleton: boolean;
  skeleton: VNode;
  class?: string;
  as?: 'div' | 'span';
  children: ComponentChildren;
}) {
  const held = useMinimumVisibleFlag(showSkeleton);
  const skeletonMounted = useLingeringFlag(held, scaledDurationMs(SKELETON_FADE_MS) + SKELETON_FADE_SLACK_MS);
  const waitingOutFloor = held && !showSkeleton;
  const classes = ['loading-fade', cls, waitingOutFloor && 'loading-fade-held'].filter(Boolean).join(' ');
  const Tag = as;
  return (
    <Tag class={classes}>
      <Tag class="loading-fade-content">{children}</Tag>
      {skeletonMounted && (
        <Tag class={`loading-fade-skeleton${held ? '' : ' loading-fade-out'}`} aria-hidden="true">
          {skeleton}
        </Tag>
      )}
    </Tag>
  );
}
