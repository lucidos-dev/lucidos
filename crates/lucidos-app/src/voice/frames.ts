import type { VoiceSessionEndReason } from '../store/thread-events/thread-event-types';

export interface AudioSpec {
  sample_rate_hz: number;
  channels: number;
  encoding: string;
}

export type ClientControl =
  | { type: 'barge_in'; reply?: number }
  | { type: 'playback_stopped'; reply: number; played_ms: number }
  | { type: 'cut_quiet'; reply: number }
  | { type: 'capture_window'; active: boolean }
  | { type: 'caller_started_speaking'; over_reply?: number }
  | { type: 'hang_up' };

export type ServerFrame =
  | { type: 'session_started'; audio: AudioSpec }
  | { type: 'user_transcript'; text: string }
  | { type: 'user_turn_ended'; transcript: string }
  | { type: 'talker_transcript'; text: string; at_ms?: number; reply_event_id?: string }
  | { type: 'talker_turn_ended'; split_after_ms?: number }
  | { type: 'interrupted' }
  | { type: 'session_ended'; reason: VoiceSessionEndReason }
  | { type: 'error'; message: string };

type PayloadField = readonly [name: string, kind: 'string' | 'object' | 'milliseconds', optional?: true];

export const SERVER_FRAME_PAYLOAD = {
  session_started: [['audio', 'object']],
  user_transcript: [['text', 'string']],
  user_turn_ended: [['transcript', 'string']],
  talker_transcript: [['text', 'string'], ['at_ms', 'milliseconds', true], ['reply_event_id', 'string', true]],
  talker_turn_ended: [['split_after_ms', 'milliseconds', true]],
  interrupted: [],
  session_ended: [['reason', 'string']],
  error: [['message', 'string']],
} as const satisfies Record<ServerFrame['type'], readonly PayloadField[]>;

const CLIENT_CONTROL_FLAGS = {
  barge_in: true,
  playback_stopped: true,
  cut_quiet: true,
  capture_window: true,
  caller_started_speaking: true,
  hang_up: true,
} satisfies Record<ClientControl['type'], true>;

export const SERVER_FRAME_TYPES: ReadonlySet<string> = new Set(Object.keys(SERVER_FRAME_PAYLOAD));

export const CLIENT_CONTROL_TYPES: ReadonlySet<string> = new Set(
  Object.keys(CLIENT_CONTROL_FLAGS),
);

export function parseServerFrame(text: string): ServerFrame | null {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return null;
  }
  if (typeof value !== 'object' || value === null) return null;
  const frame = value as Record<string, unknown>;
  const type = frame.type;
  if (typeof type !== 'string' || !SERVER_FRAME_TYPES.has(type)) return null;
  for (const [field, kind, optional] of SERVER_FRAME_PAYLOAD[type as ServerFrame['type']]) {
    const carried = frame[field];
    const valid = kind === 'milliseconds'
      ? typeof carried === 'number' && Number.isSafeInteger(carried) && carried >= 0
      : typeof carried === kind && carried !== null;
    if (valid) continue;
    if (!optional) return null;
    delete frame[field];
  }
  return frame as unknown as ServerFrame;
}
