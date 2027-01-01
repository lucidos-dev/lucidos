# 0953: A lane batch waits for a model it cannot reach

- **Status**: Accepted
- **Date**: 2026-12-28
- **Amends**: [0463](0463-landing-lane.md),
  [0487](0487-coding-agent-start-failures-fail-loudly.md),
  [0932](0932-claude-gateway-discovery-retry.md)

## Context

A lane thread whose agent lost its connection to the model ended with a failed
turn, and a failed turn failed the whole batch. A dropped VPN or Wi-Fi link thus
sent every member back to pending, though nothing was wrong with the changes.
Ordinary coding-agent threads resume after such an error up to three times. Lane
runs are excluded from that, because their end belongs to the lane.

## Decision

A lane turn that ends because the model is unreachable leaves the batch open.
The lane driver retries after 1, 2, 5 and then every 10 minutes, with no attempt
limit. Each retry is a `ContinuationRequested` with the reason
`lane_model_retry`. It resumes the same session with an instruction to check the
worktree and carry on, followed by any message the agent never read. It never
replays a prompt the agent took in, or its tool calls.

`model_is_unreachable` decides what counts, and it is an allowlist: a failed
connection, a timeout, a dropped stream, and the HTTP statuses 408, 500, 502,
503, 504 and 529. *Amended by [ADR 0954](0954-lane-failure-pauses-the-batch.md): other agent failures pause the batch for manual recovery.*

The lane snapshot carries the reason as `waiting_for_model`. One notification
opens an outage. A new run, a Stop, a Cancel or a closed lane thread ends the
wait. Sending a retry does not, so a retry that never becomes a run is sent
again. A live run on the thread drops a retry.

A retry whose unread attachment cannot be opened fails the batch, since no later
try can open it. A restart arms the wait again only when the thread's latest run
is the one that failed.

## Rationale

A person often has to reconnect the machine, and nobody can say when. Any limit
would fail the batch while they are away. Without a limit, retrying a permanent
error would never end, so an unknown error must not trigger retries.

A continuation request stores no message. A stored prompt would come back on
every later Continue, once per retry of a long outage.

The driver owns the wait because only it knows the batch. The session reports
what happened, and does not decide what the batch does.

## Consequences

- A failed batch still fails whole, as ADR 0463 says. Losing the model no longer
  fails it.
- ADR 0487 still holds for every other thread. On a lane thread, a start failure
  whose words name an unreachable model is retried. The failure card no longer
  says whether Lucidos retries.
- ADR 0932 still holds for every other thread, and for the token POST. Resuming
  a lane session is not the turn replay it rejects.
- An agent error the allowlist does not recognize leaves the batch waiting for a person.
- The workspace that handed a change off still reads "Waiting for the lander".

## Alternatives considered

- **Give lane runs the three resumes of ordinary threads.** They are spent
  within minutes, and an outage often lasts longer.
- **Retry every failure.** A refused sign-in or a usage limit would retry for
  ever, and the user would never see why.
- **Fail the batch and queue its members again.** That discards the resolution
  done so far, and ADR 0463 lets nothing but Apply queue a failed member.
- **Detect the VPN.** Lucidos would have to know each product. The model's own
  error already says that the connection failed.
