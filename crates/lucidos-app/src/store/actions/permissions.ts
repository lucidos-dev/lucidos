import { postCommandConsent, postMcpConsent, postMcpPermissionConsent } from '../../api/client';
import type { AllowScope } from '../thread-events';


export function resolveCodingAgentPermission(
  requestId: string,
  allowed: boolean,
  persist?: AllowScope,
  alwaysDeny?: boolean,
  threadId?: string,
): Promise<void> {
  return threadId !== undefined
    ? postMcpConsent(requestId, allowed, persist, alwaysDeny, threadId)
    : postMcpConsent(requestId, allowed, persist, alwaysDeny);
}

export function resolveCommandPermission(
  requestId: string,
  allowed: boolean,
  persist?: AllowScope,
  alwaysDeny?: boolean,
  threadId?: string,
): Promise<void> {
  return threadId !== undefined
    ? postCommandConsent(requestId, allowed, persist, alwaysDeny, threadId)
    : postCommandConsent(requestId, allowed, persist, alwaysDeny);
}

export function resolveMcpPermission(
  requestId: string,
  allowed: boolean,
  persist?: AllowScope,
  threadId?: string,
): Promise<void> {
  return threadId !== undefined
    ? postMcpPermissionConsent(requestId, allowed, persist, threadId)
    : postMcpPermissionConsent(requestId, allowed, persist);
}
