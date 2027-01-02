import { workspaceSignal } from './workspaceState';

import { type Signal } from '@preact/signals';
import { CALL_IDLE } from '../voice/callIdle';
import type { CallState } from '../voice/callState';

export const voiceCall: Signal<CallState> = workspaceSignal(() => CALL_IDLE);
