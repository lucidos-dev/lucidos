# 0932: Retry Claude gateway discovery, not renewal or the turn

- **Status**: Accepted, amended by [0953](0953-lane-waits-for-an-unreachable-model.md) for lane batches
- **Date**: 2026-12-24

## Context

Claude gateway renewal begins with a read-only discovery GET. A short network interruption at this step can fail a turn before either the token POST or the model POST is sent.

## Decision

Retry the discovery GET only on a tagged DNS failure or an allowlisted socket connect failure before any response. Allow up to two retries within six seconds of the first failure. Do not retry discovery for a deadline-bound call or at sign-in start.

## Rationale

Discovery is a read and can safely repeat. A renewal POST can rotate the refresh token even if Lucidos never receives the reply. Retrying it can spend the token twice. A recovery delay inside an auxiliary deadline can also push renewal too close to cancellation.

## Consequences

Queued same-origin renewals share one exhausted recovery. Exhaustion leaves the sign-in intact and reports the cause without credentials. Pi still returns the original model 401 when renewal fails after it. Direct Anthropic and turn retry policy are unchanged.

## Alternatives considered

- Retry every connect error: TLS and proxy responses can look like connect failures, but are not evidence of a short outage.
- Wait through a long VPN outage: the reconnect may require a person, and the wait would block other callers behind the refresh lock.
- Retry the whole turn: repeating a model call or tool action is not safe merely because discovery failed in one request.
