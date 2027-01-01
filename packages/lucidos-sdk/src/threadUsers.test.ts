import { describe, it } from 'vitest';
import type { ThreadUsersList, ThreadUsers } from './threadUsers';

describe('ThreadUsers matches the engine wire format', () => {
  it('names the root, a nullable driver and the watchers', () =>
    ({
      root_thread_id: '00000000-0000-0000-0000-000000000001',
      driver: { id: 'sam', name: 'Sam (A)' },
      watchers: [{ id: 'kim', name: 'Kim' }],
    }) satisfies ThreadUsers);

  it('has no driver on an undriven root thread', () =>
    ({ root_thread_id: 'r', driver: null, watchers: [] }) satisfies ThreadUsers);
});

describe('ThreadUsersList matches the engine wire format', () => {
  it('lists open root threads with their views and the caller', () =>
    ({
      items: [
        {
          root_thread_id: 'r',
          title: null,
          last_activity: '2026-01-01T00:00:00Z',
          driver: null,
          watchers: [],
          gate_open: true,
          escalated: false,
          needs_team: true,
          yours: false,
        },
      ],
      user: { id: 'kim', name: 'Kim' },
    }) satisfies ThreadUsersList);
});
