# 0865: Phase B attaches proven RC tarballs before the release tag

- **Status**: Accepted
- **Date**: 2026-12-05
- **Amends**: [ADR 0642](0642-mirror-main-moves-last.md) for Phase B draft preparation

## Context

A hosted macOS arm64 runner never acquired the v0.64.1 tag build. Its cancellation left the commit red even though the release already had the RC tarballs. A check at tag-push time could still miss the assets because Phase B attached them after pushing the tag.

## Decision

Phase B prepares the draft and attempts to attach the completed RC tarballs before pushing the release tag. The tag workflow skips its build when an authenticated lookup confirms all four tarballs and checksums are already attached.

## Rationale

The public tag triggers the workflow. Attaching the proven assets before the push gives the workflow an opportunity to see them without polling for the publisher. Pinning the RC run to the release commit preserves the artifact provenance.

## Consequences

- Missing assets or an inconclusive lookup still trigger the full tag build.
- A retry may reuse a pre-tag draft for the same candidate. Phase B rechecks the candidate ref before pushing.
- The tag history check still runs after the push. The release is published only after the asset wait succeeds or the operator explicitly allows missing tarballs. Mirror main moves last.
- If Phase B stops before the tag push, retry Phase B or use the existing abandon flow. Once the tag is up, the existing draft resume flow applies.
- Direct release still pushes its tag before it creates its draft. RC branch builds and manual backfills retain their workflow behavior.

## Alternatives considered

A bounded workflow retry could give Phase B time to attach, but would queue a redundant build whenever attachment ran beyond that window. It would also delay tag builds that actually need to run.
