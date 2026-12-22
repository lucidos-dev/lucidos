import { describe, expect, it, vi } from 'vitest';
import { signal } from '@preact/signals';
import { engineVersionStatusVersion, subscribeEngineVersionStatus } from './engineVersionStatus';

describe('version status readiness', () => {
  it('refreshes when a later preferences load settles and disposes the subscription', () => {
    const ready = signal(false);
    const refresh = vi.fn();
    const stop = subscribeEngineVersionStatus(refresh, () => ready.value);
    engineVersionStatusVersion.value++;
    expect(refresh).not.toHaveBeenCalled();
    ready.value = true;
    expect(refresh).toHaveBeenCalledTimes(1);
    engineVersionStatusVersion.value++;
    expect(refresh).toHaveBeenCalledTimes(2);
    stop();
    engineVersionStatusVersion.value++;
    expect(refresh).toHaveBeenCalledTimes(2);
  });

  it('does not re-read on first readiness when bootstrap already served the version', () => {
    const ready = signal(false);
    const dismissal = signal<string | undefined>(undefined);
    const refresh = vi.fn();
    const stop = subscribeEngineVersionStatus(refresh, () => ready.value, () => dismissal.value);
    dismissal.value = 'cached-build';
    ready.value = true;
    expect(refresh).not.toHaveBeenCalled();
    dismissal.value = 'new-dismissal';
    expect(refresh).toHaveBeenCalledOnce();
    stop();
  });

  it('leaves the initial read to bootstrap when already settled', () => {
    const refresh = vi.fn();
    const stop = subscribeEngineVersionStatus(refresh, () => true);
    expect(refresh).not.toHaveBeenCalled();
    stop();
  });

  it('refreshes when a preferences reload changes the switch dismissal', () => {
    const dismissal = signal<string | undefined>(undefined);
    const refresh = vi.fn();
    const stop = subscribeEngineVersionStatus(refresh, () => true, () => dismissal.value);
    dismissal.value = 'build-a';
    expect(refresh).toHaveBeenCalledTimes(1);
    dismissal.value = 'build-a';
    expect(refresh).toHaveBeenCalledTimes(1);
    stop();
  });
});
