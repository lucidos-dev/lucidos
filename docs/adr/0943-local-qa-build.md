# 0943: Local QA builds require an explicit mode, not a missing updater key

- **Status**: Accepted
- **Date**: 2026-12-26

## Context

The packaged smoke needs the same signed executable code as a release, but no update archive. Tauri requested the updater key after compilation and stopped before Developer ID signing. The leftover ad hoc app could not establish that a signed package works.

## Decision

Use `build-dmg.sh --local-qa` for the smoke (ADR 0016). Drop release credentials, turn off updater artifacts in the build overlay and stop after signing and verifying the app.

## Rationale

A build host can inherit release secrets. The caller's intent, not key availability, must decide which artifacts the build makes. Only the app and its bundled code can prove what the harness will launch.

## Consequences

The smoke needs a clean tree, a Developer ID Application identity and access to Apple's timestamp service. Both producer and consumer check signatures, entitlements and the gateway build ID. QA clears old app and updater outputs, so use a separate checkout from any release in progress.

QA does not exercise distribution. DMG builds still require the configured updater key, and release gates still inspect the repacked payload.

## Alternatives considered

- Disabling updater artifacts whenever a key is missing would hide release misconfiguration.
- Giving the smoke a release key would grant signing authority it does not need.
- Accepting an ad hoc build would miss hardened runtime and entitlement failures.
