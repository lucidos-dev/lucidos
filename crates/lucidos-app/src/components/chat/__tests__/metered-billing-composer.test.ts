import { describe, expect, it } from 'vitest';
import {
  findLatestPendingQuestion,
  rungPickerDisabledReason,
} from '../prompt-input-helpers';
import type { ThreadState } from '../../../store/thread-events';

function makeThreadWithPermissionCard(action: string): ThreadState {
  return {
    meta: {
      id: 'thread-1',
      title: 'Pi thread',
      state: 'active',
      status: 'waiting_for_user_answer',
      source: 'coding_agent',
      coding_agent: 'pi',
      created_at: '2026-12-17T00:00:00Z',
      updated_at: '2026-12-17T00:00:00Z',
      message_count: 1,
      home: false,
    },
    eventsLoaded: true,
    events: [
      {
        id: 'ev-1',
        sequence: 1,
        timestamp: '2026-12-17T00:00:00Z',
        type: 'UserQuestionAsked',
        tool_use_id: 'perm-1',
        cc_session_id: '',
        question: 'Continue on Vertex AI?',
        options: [
          { id: 'opt-1', label: 'Continue on Vertex AI (metered)', description: 'Resume' },
          { id: 'opt-2', label: 'Cancel', description: 'Cancel' },
        ],
        multi_select: false,
        permission_request: {
          action,
          choices: {
            'opt-1': { kind: 'grant', lifetime: 'once', holder: { kind: 'thread', thread_id: 'thread-1' } },
            'opt-2': { kind: 'refuse' },
          },
        },
      } as never,
    ],
    pendingUserMessages: [],
    streamingText: '',
    streamingThought: '',
    streamingAgentText: '',
    streamingAgentThought: '',
    activeTools: new Map(),
    sideQuestions: [],
  } as unknown as ThreadState;
}

describe('metered billing composer rung picker', () => {
  it('preserves permissionAction and keeps rung picker enabled for continue-on-metered-billing', () => {
    const thread = makeThreadWithPermissionCard('continue-on-metered-billing');
    const pending = findLatestPendingQuestion(thread);
    expect(pending?.permissionAction).toBe('continue-on-metered-billing');
    expect(rungPickerDisabledReason(true, 'pi', pending?.permissionAction)).toBeNull();
  });

  it('keeps rung picker disabled for other pending permission cards', () => {
    const thread = makeThreadWithPermissionCard('start-trigger-coding-agent');
    const pending = findLatestPendingQuestion(thread);
    expect(pending?.permissionAction).toBe('start-trigger-coding-agent');
    expect(rungPickerDisabledReason(true, 'pi', pending?.permissionAction)).toBeTruthy();
  });
});
