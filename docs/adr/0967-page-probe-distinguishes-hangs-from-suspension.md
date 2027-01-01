# 0967: A page probe distinguishes a hung window from a suspended page, amending 0660

- **Status**: Accepted
- **Date**: 2026-12-29

## Context

Two desktop windows stopped running JavaScript while the display was off.
The engine and the native shell stayed alive. Both pages had last reported
hidden, so [ADR 0660](0660-covered-window-suspension-is-not-a-crash.md) parked
them. That rule leaves a hung hidden page parked until it gains focus. Even
then the heartbeat watchdog waits for silence before it reloads the page.

## Decision

Send a *page probe* after the document's first heartbeat. Reload only that
window if WebKit does not answer the probe within 10 seconds, subject to a
per-window cooldown. The heartbeat policy in ADR 0660 still applies.

## Rationale

WebKit takes a foreground assertion to evaluate JavaScript. A suspended page
can answer; a hung page cannot. Any callback counts, even if WebKit reports
an error while evaluating the script. Waiting for a heartbeat before probing
also avoids a wry callback that can be lost before the first navigation commits.

The timeout runs on a separate thread. A window query that blocks the tick
thread cannot stop the deadline thread from logging a hang. It uses the cached
origin, not the full URL, along with the label, timing and visibility. The
response deadline starts at evaluation. If dispatch stalls first, the deadline
thread logs that delay without treating it as evidence against the page.

## Consequences

- Focus sends a probe immediately. Watched windows get one per watchdog tick;
  parked windows get one every five minutes. An answering parked page is not
  reloaded by the probe.
- Both watchdogs use the same reload path. A reload resets the heartbeat clock
  and waits for a new document's beat before probing again. If that document
  never beats, the heartbeat watchdog still handles the retry. If the probe's
  reload never commits, the heartbeat watchdog retries with its usual backoff
  even while parked. A navigation commit ends this exception.
- The probe cooldown starts at 60 seconds and doubles to the same cap as the
  heartbeat backoff. A successful probe of the replacement page clears it.
- The native event loop still has to execute the navigation. A stalled event
  loop can prevent recovery even though a pending probe times out and logs.

## Alternatives considered

- Shorten the heartbeat timeout. A hung hidden page still looks parked, and a
  shorter timeout makes legitimate pauses more likely to trigger a reload.
- Run timeouts on the watchdog tick. A focus probe could wait for the next
  tick, and a blocked window query could prevent the hang from being logged.
