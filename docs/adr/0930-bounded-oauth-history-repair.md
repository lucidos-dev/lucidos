# 0930: Redact OAuth event content at ingress and repair legacy history only with bounded verified-device approval

- **Status**: Accepted
- **Date**: 2026-12-23

## Context

Legacy event payloads could contain an opaque OAuth value. When the account rotated, a reader masking against current values could no longer identify that old value. A thread's first-message preview is stored independently of the event log, and some readers derive shorter display text from it.

## Decision

Mask known OAuth access and refresh values before publishable event content is persisted or broadcast. Fresh readers mask active values before making snippets and fallback titles. Ordinary OAuth rotation never scans history.

A live frame can carry a thread title even when the event itself has no text. Take one mask snapshot before opening the append, and use it for the attached thread and ancestor summaries. If lookup fails, a content-free event can still land without its summary. Read-only masking of a legacy admission never rewrites its stored retry proof.

Keep a narrow exception to the append-only log for owner-approved maintenance. Dry run and apply each need a verified-device **Allow once**. Each grant binds the requesting thread, workspace, target thread, closed sequence range and mode. No broad or standing grants, typed answers, or cookie-only fallback can approve this action.

## Rationale

Write-time redaction keeps a value masked after rotation. Readers still need defense in depth for old payloads and projections. The existing sealed OAuth account rows supply exact matches; a producer already holding a token uses it before handing off its output. Refresh tokens do not enter the subprocess environment.

## Consequences

Repair matches at most 500 selected events and the target thread's first-message preview. The preview is separately named on the card because it has no source event ID. Apply preserves event identity, order, routing fields, unrelated rows, and explicit titles. The normal payload update trigger rebuilds the affected message-search rows. Updating event payloads advances the existing history generation ([ADR 0905](0905-disposable-event-projection-checkpoints.md)); a preview-only repair or a no-op issues no event update.

Dry runs report counts without rewriting history. Permission events record the authorization, and the command reports only counts and preview status after the transaction ends.

None of this revokes credentials or cleans copies already shared, backups, transformed or fragmented values, or retired values no longer held by the workspace. If an exposure is suspected, revoke the credential at its issuer as a separate step.

### Runbook

Run from a coding-agent thread in the target workspace. Use `lucidos events query --thread-id` to identify the closed sequence range by metadata, not token text. Start with:

```sh
lucidos repair-oauth-history --workspace WORKSPACE --thread THREAD_UUID \
  --first-sequence FIRST --last-sequence LAST
```

If the command returns a permission request ID, pass only that ID to the question tool. Wait for the owner to approve on a verified device. Then repeat the identical command in the requesting thread. Dry run is the default. To repair the matches, add `--apply` and follow the same flow for a separate permission.

Stop on a refusal or an unknown outcome; do not automatically retry an uncertain write. A new approved dry run can check the remaining matches. Split an oversized range into smaller closed ranges. The operation never accepts a token as input.

## Alternatives considered

- **Read-time masking alone:** fails after rotation and after a display projection cuts through a value.
- **Retain retired tokens or build a digest index:** extends the lifetime of credential material and is not needed for newly written events.
- **Rewrite on rotation, reconnect or read:** makes ordinary work mutate the append-only event log, introduces unbounded scans, and lacks owner intent.
- **Infer the preview's source event:** the projection does not carry that provenance. Bind the preview itself to the approval instead.
