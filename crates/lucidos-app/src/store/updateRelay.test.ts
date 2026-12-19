import { describe, it, expect, beforeEach } from 'vitest';
import {
  RELAY_GIVE_UP_MS,
  RELAY_MISSING_GRACE_MS,
  confirmRelayedUpdate,
  loadRelayedUpdate,
  relayAvailable,
  relayClientReady,
  saveRelayedUpdate,
  settleRelay,
} from './updateRelay';
import { updateRelay, releaseCheck, type RelayedUpdate } from './store';
import type { UpdateRelayRequest, GatewayStatus, ReleaseCheck } from '../api/client/control';

const MARKER: RelayedUpdate = { id: 'r-1', version: '1.3.0', fromVersion: '1.2.0', since: 1_000 };
const UNCONFIRMED: RelayedUpdate = {
  ...MARKER, id: null, version: null, clientRequestId: 'browser-ticket', previousRequestId: 'stale',
  requestError: 'lost connection',
};

function check(current: string, latest: string | null = '1.3.0'): ReleaseCheck {
  return {
    enabled: true,
    supported: true,
    current_version: current,
    checked_at: null,
    last_error: null,
    latest: latest ? { version: latest, notes: null, install: 'desktop-app', command: null } : null,
    update_address: null,
    update_address_error: null,
  };
}

function status(current: string, relay: UpdateRelayRequest | null): GatewayStatus {
  return {
    build_id: 'b',
    update_available: false,
    release_check: check(current),
    update_relay: { client: { version: current, blocker: null }, request: relay },
  };
}

function relay(state: UpdateRelayRequest['state'], progress: UpdateRelayRequest['progress'], id = 'r-1'): UpdateRelayRequest {
  return { id, version: '1.3.0', state, progress };
}

describe('settleRelay', () => {
  it('requires the requested prerelease and ignores metadata-only changes', () => {
    const marker = { ...MARKER, fromVersion: '9.9.0-nightly.1', version: '9.9.0-rc.2' };
    expect(settleRelay(marker, status('9.9.0-rc.2', null), 2_000).kind).toBe('succeeded');
    expect(settleRelay(marker, status('9.9.0-nightly.2', null), 2_000).kind).toBe('waiting');
    expect(settleRelay(marker, status('9.9.0-nightly.1+build', null), 2_000).kind).toBe('waiting');
  });

  it('calls a newer running version a success, whatever the relay says', () => {
    expect(settleRelay(MARKER, status('1.3.0', null), 2_000)).toEqual({ kind: 'succeeded', version: '1.3.0' });
  });

  it('passes a running frame through', () => {
    const frame = { version: '1.3.0', phase: 'downloading' as const, downloaded: 5, total: 10 };
    expect(settleRelay(MARKER, status('1.2.0', relay('running', frame)), 2_000))
      .toEqual({ kind: 'progress', frame, marker: MARKER });
  });

  it('passes an ending frame through', () => {
    const frame = { version: '1.3.0', phase: 'bundle-swap-failed' as const, message: 'Reinstall Lucidos from the .dmg to recover.' };
    expect(settleRelay(MARKER, status('1.2.0', relay('ended', frame)), 2_000)).toEqual({ kind: 'ended', frame });
  });

  it('waits while the request is unclaimed or the run has said nothing yet', () => {
    expect(settleRelay(MARKER, status('1.2.0', relay('requested', null)), 2_000)).toEqual({ kind: 'waiting', marker: MARKER });
    expect(settleRelay(MARKER, status('1.2.0', relay('running', null)), 2_000)).toEqual({ kind: 'waiting', marker: MARKER });
  });

  it('waits through a gateway outage, then gives up', () => {
    expect(settleRelay(MARKER, null, MARKER.since + 1)).toEqual({ kind: 'waiting', marker: MARKER });
    expect(settleRelay(MARKER, null, MARKER.since + RELAY_GIVE_UP_MS)).toEqual({ kind: 'did-not-run' });
  });

  it('gives up on a request that never moves', () => {
    expect(settleRelay(MARKER, status('1.2.0', relay('requested', null)), MARKER.since + RELAY_GIVE_UP_MS))
      .toEqual({ kind: 'did-not-run' });
  });

  it('allows a vanished request 90 seconds on the old version, but fails on a superseding ticket', () => {
    const missing = { ...MARKER, missingSince: 2_000 };
    const oldVersion = status('1.2.0', null);
    expect(settleRelay(MARKER, oldVersion, 2_000)).toEqual({ kind: 'waiting', marker: missing });
    expect(settleRelay(missing, oldVersion, 2_000 + RELAY_MISSING_GRACE_MS - 1)).toEqual({ kind: 'waiting', marker: missing });
    expect(settleRelay(missing, oldVersion, 2_000 + RELAY_MISSING_GRACE_MS)).toEqual({ kind: 'did-not-run' });
    expect(settleRelay(MARKER, status('1.2.0', relay('running', null, 'r-2')), 2_000)).toEqual({ kind: 'did-not-run' });
  });

  it('clears the grace clock during an outage or when the ticket reappears', () => {
    const missing = { ...MARKER, missingSince: 2_000 };
    const expired = 2_000 + RELAY_MISSING_GRACE_MS;
    const waiting = { kind: 'waiting', marker: MARKER };
    expect(settleRelay(missing, null, expired)).toEqual(waiting);
    expect(settleRelay(missing, { build_id: 'b', update_available: false }, expired)).toEqual(waiting);
    expect(settleRelay(missing, status('1.2.0', relay('running', null)), expired)).toEqual(waiting);
  });

  it.each(['requested', 'running'] as const)('learns the target from a correlated %s ticket', (state) => {
    const request = { ...relay(state, null), client_request_id: UNCONFIRMED.clientRequestId };
    const current = status('1.3.0', request);
    expect(settleRelay(UNCONFIRMED, current, 2_000)).toEqual({ kind: 'succeeded', version: '1.3.0' });
    expect(settleRelay(UNCONFIRMED, status('1.3.0', null), 2_000).kind).toBe('waiting');
  });

  it('adopts the gateway ticket version even when the pre-request target was higher', () => {
    const higherTarget: RelayedUpdate = { ...UNCONFIRMED, version: '2.0.0' };
    const ticket = { id: 'r-1', version: '1.3.0', client_request_id: UNCONFIRMED.clientRequestId };
    expect(confirmRelayedUpdate(higherTarget, ticket)).toMatchObject({ id: 'r-1', version: '1.3.0' });
    const adopted = settleRelay(
      higherTarget,
      status('1.2.0', { ...ticket, state: 'running', progress: null }),
      2_000,
    );
    expect(adopted).toMatchObject({ kind: 'waiting', marker: { id: 'r-1', version: '1.3.0' } });
    if (adopted.kind === 'waiting') {
      expect(settleRelay(adopted.marker, status('1.3.0', null), 3_000)).toEqual({ kind: 'succeeded', version: '1.3.0' });
    }
  });

  it('reports a fast failure matching the client ID, but ignores unrelated or legacy ended tickets', () => {
    const frame = { phase: 'failed' as const, version: null, message: 'download failed' };
    const ended = relay('ended', frame, 'r-2');
    const settle = (request: UpdateRelayRequest) => settleRelay(UNCONFIRMED, status('1.2.0', request), 2_000);
    expect(settle({ ...ended, client_request_id: UNCONFIRMED.clientRequestId })).toEqual({ kind: 'ended', frame });
    expect(settle({ ...ended, client_request_id: 'other-device' }).kind).toBe('waiting');
    expect(settle(ended).kind).toBe('waiting');
  });

  it('uses only a new live ticket as a fallback against an older gateway', () => {
    const settle = (request: UpdateRelayRequest) => settleRelay(UNCONFIRMED, status('1.2.0', request), 2_000);
    expect(settle(relay('running', null, 'stale'))).toMatchObject({ marker: { id: null } });
    expect(settle({ ...relay('running', null), client_request_id: 'other-device' })).toMatchObject({ marker: { id: null } });
    expect(settle(relay('running', null))).toMatchObject({ marker: { id: 'r-1', version: '1.3.0' } });
  });

  it('keeps the POST error only until a matching ticket is adopted', () => {
    const missing = { ...UNCONFIRMED, missingSince: 2_000 };
    const expired = 2_000 + RELAY_MISSING_GRACE_MS;
    expect(settleRelay(missing, status('1.2.0', null), expired))
      .toEqual({ kind: 'did-not-run', requestError: 'lost connection' });
    expect(settleRelay(UNCONFIRMED, null, MARKER.since + RELAY_GIVE_UP_MS))
      .toEqual({ kind: 'did-not-run', requestError: 'lost connection' });
    expect(settleRelay(missing, status('1.2.0', relay('requested', null)), expired))
      .toMatchObject({ marker: { id: 'r-1', requestError: undefined, missingSince: undefined } });
  });

  it('needs the requested release, not just any newer version', () => {
    expect(settleRelay(MARKER, status('1.2.5', null), 2_000).kind).toBe('waiting');
    expect(settleRelay(MARKER, status('1.4.0', null), 2_000)).toEqual({ kind: 'succeeded', version: '1.4.0' });
  });

  it('keeps reporting a slow download until the 15-minute deadline', () => {
    const frame = { version: '1.3.0', phase: 'downloading' as const, downloaded: 5, total: 10 };
    const downloading = status('1.2.0', relay('running', frame));
    const deadline = MARKER.since + 15 * 60_000;

    expect(settleRelay(MARKER, downloading, deadline - 1)).toEqual({ kind: 'progress', frame, marker: MARKER });
    expect(settleRelay(MARKER, downloading, deadline)).toEqual({ kind: 'did-not-run' });
  });

  it('gives up on a run whose last frame never moves on', () => {
    const frame = { version: '1.3.0', phase: 'relaunching' as const };
    expect(settleRelay(MARKER, status('1.2.0', relay('running', frame)), MARKER.since + RELAY_GIVE_UP_MS))
      .toEqual({ kind: 'did-not-run' });
  });

  it('never calls an older or equal version a success', () => {
    for (const current of ['1.2.0', '1.1.9']) {
      expect(settleRelay(MARKER, status(current, null), 2_000).kind).toBe('waiting');
    }
  });
});

describe('relayAvailable', () => {
  beforeEach(() => {
    releaseCheck.value = check('1.2.0');
    updateRelay.value = { client: { version: '1.2.0', blocker: null }, request: null };
  });

  it('is available for an attached, unblocked client behind the newest release', () => {
    expect(relayAvailable(false)).toBe(true);
  });

  it('is not available without a client or with a blocker', () => {
    updateRelay.value = null;
    expect(relayAvailable(true)).toBe(false);
    updateRelay.value = { client: { version: '1.2.0', blocker: 'needs a password' }, request: null };
    expect(relayAvailable(true)).toBe(false);
  });

  it('is not available to a client already on the newest release the gateway knows', () => {
    updateRelay.value = { client: { version: '1.3.0', blocker: null }, request: null };
    expect(relayAvailable(false)).toBe(false);
    expect(relayAvailable(true)).toBe(false);
  });

  it('takes the caller\'s word while the gateway knows no release', () => {
    releaseCheck.value = check('1.2.0', null);
    expect(relayAvailable(false)).toBe(false);
    expect(relayAvailable(true)).toBe(true);
  });
});

describe('relayClientReady', () => {
  it('needs an attached client with no blocker', () => {
    updateRelay.value = null;
    expect(relayClientReady()).toBe(false);
    updateRelay.value = { client: { version: '1.2.0', blocker: 'needs a password' }, request: null };
    expect(relayClientReady()).toBe(false);
    updateRelay.value = { client: { version: '1.2.0', blocker: null }, request: null };
    expect(relayClientReady()).toBe(true);
  });
});

describe('the relayed-update marker', () => {
  beforeEach(() => localStorage.clear());

  it('survives a reload', () => {
    saveRelayedUpdate(MARKER);
    expect(loadRelayedUpdate()).toEqual(MARKER);
    saveRelayedUpdate(null);
    expect(loadRelayedUpdate()).toBeNull();
  });

  it('preserves the grace clock and correlation fields across reloads', () => {
    const marker = { ...UNCONFIRMED, missingSince: 2_000 };
    saveRelayedUpdate(marker);
    expect(loadRelayedUpdate()).toEqual(marker);
  });

  it('drops a marker it cannot read', () => {
    for (const raw of ['not json', '{"id":"r-1"}', '42']) {
      localStorage.setItem('lucidos.relayed-update', raw);
      expect(loadRelayedUpdate()).toBeNull();
    }
  });
});
