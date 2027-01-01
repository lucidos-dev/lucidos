# 0936: Size Tall at two by three cells and read local video orientation before rendering.

- **Status**: Accepted
- **Date**: 2026-12-24

## Context

A one-cell portrait video was too narrow on a phone. Waiting for a poster also made the card change shape after it appeared.

## Decision

Use two columns and three rows for Tall, between Large and XL in size order. For inline widgets, read local video dimensions before drawing the box.

## Rationale

Two cells fill a phone column. The engine can read the track dimensions and rotation without decoding frames or transferring video to the browser.

## Consequences

Existing Tall tiles grow. Inline cards wait for the app manifest and allow up to 1.5 seconds for dimensions. User picks still win. Unknown shapes keep the poster fallback.

## Alternatives considered

Matching the nearest aspect ratio would select XL for widescreen video, contradicting the player. Use Tall for portrait when available and the declared default otherwise. Never fetch remote clips on the server.
