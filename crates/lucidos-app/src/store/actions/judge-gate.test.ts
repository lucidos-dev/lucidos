import { beforeEach, describe, expect, it, vi } from 'vitest';

const getWaitingJudgeGate = vi.hoisted(() => vi.fn());
vi.mock('../../api/client', () => ({ getWaitingJudgeGate }));
const handleNavigationRequest = vi.hoisted(() => vi.fn());
vi.mock('./navigation-dispatch', () => ({ handleNavigationRequest }));

import { openWaitingJudgeGate, waitingJudgeGateTarget } from './judge-gate';
import { COMMAND_JUDGE_SETTINGS } from '../../utils/commandJudgeSettings';

beforeEach(() => {
  getWaitingJudgeGate.mockReset();
  handleNavigationRequest.mockReset();
});

describe('the judge-failing notification tap', () => {
  it('opens the card the engine names at tap time', async () => {
    getWaitingJudgeGate.mockResolvedValue({ thread_id: 't-2', event_id: 'e-9' });
    expect(await waitingJudgeGateTarget()).toEqual({ target: 'thread', id: 't-2', event_id: 'e-9' });
  });

  it('opens the Command judge setting once no card waits', async () => {
    getWaitingJudgeGate.mockResolvedValue(null);
    const signal = new AbortController().signal;
    await openWaitingJudgeGate(signal);
    expect(handleNavigationRequest).toHaveBeenCalledWith(COMMAND_JUDGE_SETTINGS, { notificationSignal: signal });
  });

  it('lets a failed lookup reach the caller', async () => {
    getWaitingJudgeGate.mockRejectedValue(new Error('offline'));
    await expect(openWaitingJudgeGate()).rejects.toThrow('offline');
    expect(handleNavigationRequest).not.toHaveBeenCalled();
  });
});
