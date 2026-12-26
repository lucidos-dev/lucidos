import { expect, test } from 'vitest';
import type { DeviceInfo } from '../api/types';

const joined = {
  "id": "pair:phone",
  "name": "Work phone",
  "pairing_label": "iPhone",
  "user_agent": "Lucidos-Desktop (Macintosh)",
  "push_enabled": false,
  "last_seen_at": "2026-12-21T12:00:00Z",
  "created_at": "2026-12-20T12:00:00Z",
  "replaced_ids": [],
  "description": "Lucidos desktop app on macOS",
  "opened_in_workspace": true,
  "access": {
    "kind": "relayed",
    "pairing_id": "pair",
    "pairing_label": "Other gateway",
    "native_id": "phone",
    "last_seen_at": "2026-12-21T12:00:00Z",
    "stale": false
  },
  "approval": "passkey",
  "standing": "current",
  "revoke_via": { "route": "caller-home", "device_id": "phone" }
} satisfies DeviceInfo;

test('parses the engine device row, including gateway facts and the native revoke target', () => {
  const parsed: DeviceInfo = JSON.parse(JSON.stringify(joined));
  expect(parsed.access?.kind).toBe('relayed');
  expect(parsed.revoke_via?.device_id).toBe('phone');
  expect(parsed.description).toBe('Lucidos desktop app on macOS');
  expect(parsed.opened_in_workspace).toBe(true);
});

test('an older engine row remains valid without the additive fields', () => {
  const { id, name, pairing_label, user_agent, push_enabled, last_seen_at, created_at } = joined;
  const legacy: DeviceInfo = { id, name, pairing_label, user_agent, push_enabled, last_seen_at, created_at };
  expect(legacy.access).toBeUndefined();
  expect(legacy.standing).toBeUndefined();
});
