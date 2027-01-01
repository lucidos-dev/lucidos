import { TERMINAL_INPUT_QUEUE_BYTES } from '@lucidos/engine-constants';
import type { TerminalExitCause } from '../generated/thread-event-wire';
import type { ConnectionState } from './connection';
import type { InputRefusal } from './frames';
import { relayBlockedText } from '../utils/socketProbe';

export type TerminalPhase =
  | { kind: 'checking' }
  | { kind: 'off' }
  | { kind: 'none' }
  | { kind: 'failed'; message: string }
  | { kind: 'relay-blocked'; gateway: string }
  | { kind: 'live'; state: ConnectionState };

const EXIT_CAUSE_TEXT: Record<TerminalExitCause, string> = {
  exited: 'The shell exited.',
  killed: 'It was killed.',
  archived: 'The thread was archived.',
  discarded: 'The thread was discarded.',
  deleted: 'The thread was deleted.',
  'idle-timeout': 'It sat idle too long.',
  disabled: 'Terminal was turned off.',
  'engine-stopped': 'Lucidos restarted.',
};

export function exitCauseText(cause: TerminalExitCause, status: number | null): string {
  if (cause === 'exited' && status !== null && status !== 0) return `The shell exited with status ${status}.`;
  return EXIT_CAUSE_TEXT[cause];
}

const INPUT_REFUSAL_TEXT: Record<InputRefusal, string> = {
  busy: 'The terminal is busy, so your last input was not sent. Wait, or press Ctrl-C to stop the running program.',
  'too-large': `That paste is too large for the terminal. The limit is ${TERMINAL_INPUT_QUEUE_BYTES / 2 ** 20} MiB.`,
};

export function inputRefusalText(reason: InputRefusal): string {
  return INPUT_REFUSAL_TEXT[reason];
}

export function terminalStatusText(phase: TerminalPhase): string {
  switch (phase.kind) {
    case 'checking': return '';
    case 'off': return 'Terminal is off.';
    case 'none': return 'No shell is running.';
    case 'failed': return phase.message;
    case 'relay-blocked': return relayBlockedText(phase.gateway);
    case 'live':
      switch (phase.state.kind) {
        case 'connecting':
        case 'attached': return '';
        case 'reconnecting': return 'Reconnecting…';
        case 'ended':
        case 'gone': return 'Shell ended.';
        case 'disabled': return 'Terminal is off.';
      }
  }
}
