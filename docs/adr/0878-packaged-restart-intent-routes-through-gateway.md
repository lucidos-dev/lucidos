# 0878: The packaged client asks the gateway to attest restart intent

- **Status**: Accepted
- **Date**: 2026-12-08

## Context

[ADR 0203](0203-packaged-restart-intent-goes-straight-to-the-engines.md) sent the packaged client's restart intent directly to each engine. Under [ADR 0647](0647-only-a-signed-claim-proves-the-owner.md), an unstamped device ID no longer establishes a device actor. The engines rejected those announcements and classified the resulting shutdowns as unattributed. Interrupted threads required manual Continue.

## Decision

The desktop client sends its saved workspace-to-device map to the gateway just before invoking `launchctl`. Only a process authenticated by the machine-local token may call the route.

For each running stack, the gateway uses the saved ID for that workspace when it is valid. Otherwise it can use a valid ID from the same map that is registered in the gateway's device directory. Without an ID or stamp key, it skips the stack. It fans out signed requests over the engine sockets and returns the number of engines that acknowledged.

## Rationale

The client knows a person asked to restart. The gateway has the in-memory keys needed to attest the actor to each engine. The engine keeps its existing proxy refusal and accepts the gateway's signed internal request without any change to recovery.

## Consequences

- Attributed teardowns again qualify for automatic resume. Crashes and health-driven respawns still require manual Continue.
- The desktop client no longer reads engine port files to announce intent. It waits for the gateway's bounded response before signalling the service.
- An unavailable gateway or failed response does not prevent a restart or quit. The upgrade from a release without this fix can still require manual Continue.

## Alternatives considered

**Keep the direct request.** It would need a signing key in the client or weaker checks in the engine. Both would break the attestation boundary.

**Have the browser announce first.** It cannot coordinate the final pre-signal step with native update success. A cancelled or failed update could leave an intent behind.
