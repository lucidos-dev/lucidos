import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import type { JSX, RefObject } from 'preact';
import {
  LOADER_MIN_VISIBLE_MS,
  SPINNER_DELAY_MS,
  useDelayedFlag,
  useMinimumVisibleFlag,
} from '../../hooks/useDelayedLoading';
import { MAX_ATTEMPTS, isRetryableImageSrc, retryDelayMs, retrySrc } from '../../utils/imageRetry';
import { ImageIcon, RetryIcon } from './icons';
import { runTimeout } from '../../store/workspaceRun';

export type ImageLoadState = 'loading' | 'loaded' | 'failed';

export interface ImageLoadController {
  imgRef: RefObject<HTMLImageElement>;
  effectiveSrc: string;
  state: ImageLoadState;
  frameState: ImageLoadState;
  showSkeleton: boolean;
  onLoad: () => void;
  onError: () => void;
  retry: () => void;
}

export function useImageLoadState(
  src: string,
  options?: { onTerminalError?: () => void; retry?: boolean },
): ImageLoadController {
  const retryEnabled = options?.retry ?? true;
  const [trackedSrc, setTrackedSrc] = useState(src);
  const [state, setState] = useState<ImageLoadState>('loading');
  const [attempt, setAttempt] = useState(0);
  const [manualRetry, setManualRetry] = useState(0);
  const imgRef = useRef<HTMLImageElement>(null);
  const prevSrcRef = useRef(src);
  const timerRef = useRef<number | null>(null);
  const onTerminalErrorRef = useRef(options?.onTerminalError);
  onTerminalErrorRef.current = options?.onTerminalError;

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  useLayoutEffect(() => {
    clearTimer();
    const swapped = prevSrcRef.current !== src;
    prevSrcRef.current = src;
    setTrackedSrc(src);
    setAttempt(0);
    setManualRetry(0);
    const img = imgRef.current;
    if (!swapped && img && img.complete && img.naturalWidth > 0 && img.getAttribute('src') === src) {
      setState('loaded');
    } else {
      setState('loading');
    }
    return clearTimer;
  }, [src, clearTimer]);

  const srcChanged = src !== trackedSrc;
  const activeState: ImageLoadState = srcChanged ? 'loading' : state;
  const activeAttempt = srcChanged ? 0 : attempt;
  const activeManualRetry = srcChanged ? 0 : manualRetry;
  const retryIndex = activeManualRetry * (MAX_ATTEMPTS + 1) + activeAttempt;
  const effectiveSrc = retrySrc(src, retryIndex);

  useEffect(() => {
    if (retryIndex === 0 || effectiveSrc !== src) return;
    const img = imgRef.current;
    if (!img) return;
    img.src = '';
    img.src = src;
  }, [retryIndex, effectiveSrc, src]);

  const onLoad = useCallback(() => {
    clearTimer();
    setState('loaded');
  }, [clearTimer]);

  const onError = useCallback(() => {
    if (timerRef.current !== null) return;
    if (retryEnabled && isRetryableImageSrc(src) && activeAttempt < MAX_ATTEMPTS) {
      timerRef.current = runTimeout(() => {
        timerRef.current = null;
        setAttempt((a) => a + 1);
      }, retryDelayMs(activeAttempt));
      return;
    }
    setState('failed');
    onTerminalErrorRef.current?.();
  }, [retryEnabled, src, activeAttempt]);

  const retry = useCallback(() => {
    clearTimer();
    setAttempt(0);
    setManualRetry((n) => n + 1);
    setState('loading');
  }, [clearTimer]);

  const delayedLoading = useDelayedFlag(activeState === 'loading', SPINNER_DELAY_MS);
  const heldSkeleton = useMinimumVisibleFlag(delayedLoading, LOADER_MIN_VISIBLE_MS);
  const showSkeleton = activeState !== 'failed' && heldSkeleton;
  const frameState: ImageLoadState = activeState === 'failed'
    ? 'failed'
    : showSkeleton || activeState === 'loading'
      ? 'loading'
      : 'loaded';

  return {
    imgRef,
    effectiveSrc,
    state: activeState,
    frameState,
    showSkeleton,
    onLoad,
    onError,
    retry,
  };
}

export function ImageLoadingSkeleton() {
  return (
    <span class="image-loading-skeleton" aria-hidden="true">
      <span class="sk-bar image-loading-shimmer" />
      <ImageIcon className="image-loading-icon" />
    </span>
  );
}

export function ImageLoadFailed({
  onRetry,
  compact = false,
  interactive = true,
}: {
  onRetry: () => void;
  compact?: boolean;
  interactive?: boolean;
}) {
  if (compact) {
    return (
      <span class="image-loading-failed image-loading-failed-compact">
        <button
          type="button"
          class="image-loading-retry image-loading-retry-compact"
          tabIndex={interactive ? undefined : -1}
          onClick={(e) => {
            e.stopPropagation();
            onRetry();
          }}
          aria-label="Retry image"
          data-tooltip="Retry image"
        >
          <RetryIcon />
        </button>
      </span>
    );
  }
  return (
    <span class="image-loading-failed" role={interactive ? 'status' : undefined}>
      <ImageIcon className="image-loading-failed-icon" />
      <span class="image-loading-failed-label">Image unavailable</span>
      <button
        type="button"
        class="image-loading-retry"
        tabIndex={interactive ? undefined : -1}
        onClick={(e) => {
          e.stopPropagation();
          onRetry();
        }}
      >
        <RetryIcon />
        <span>Retry</span>
      </button>
    </span>
  );
}

export type ImageFrameProps = Omit<JSX.IntrinsicElements['img'], 'src'> & {
  src: string;
  frameClass?: string;
  compact?: boolean;
  retry?: boolean;
  onTerminalError?: () => void;
};

export function ImageFrame({
  src,
  frameClass,
  compact = false,
  retry = true,
  onTerminalError,
  onLoad,
  onError,
  ...rest
}: ImageFrameProps) {
  const loader = useImageLoadState(src, { onTerminalError, retry });

  return (
    <span
      class={frameClass ? `image-loading-frame ${frameClass}` : 'image-loading-frame'}
      data-image-state={loader.frameState}
      data-image-skeleton={loader.showSkeleton ? '' : undefined}
    >
      <img
        ref={loader.imgRef}
        src={loader.effectiveSrc}
        onLoad={(e) => {
          loader.onLoad();
          if (typeof onLoad === 'function') onLoad(e);
        }}
        onError={(e) => {
          loader.onError();
          if (typeof onError === 'function') onError(e);
        }}
        {...rest}
      />
      {loader.showSkeleton && <ImageLoadingSkeleton />}
      {loader.state === 'failed' && <ImageLoadFailed onRetry={loader.retry} compact={compact} />}
    </span>
  );
}
