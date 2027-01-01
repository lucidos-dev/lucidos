import type { NavigateUi } from '@lucidos/sdk';
import { getWaitingJudgeGate } from '../../api/client';
import { COMMAND_JUDGE_SETTINGS } from '../../utils/commandJudgeSettings';
import { handleNavigationRequest } from './navigation-dispatch';

export async function waitingJudgeGateTarget(): Promise<NavigateUi> {
  const gate = await getWaitingJudgeGate();
  return gate ? { target: 'thread', id: gate.thread_id, event_id: gate.event_id } : COMMAND_JUDGE_SETTINGS;
}

export async function openWaitingJudgeGate(signal?: AbortSignal): Promise<unknown> {
  const to = await waitingJudgeGateTarget();
  return handleNavigationRequest(to, { notificationSignal: signal });
}
