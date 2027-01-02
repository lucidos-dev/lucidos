# 0987: The Tree backfill cap, its estimate and its unpriced pause read only the prices Lucidos ships, never the workspace's price file

- **Status**: Accepted
- **Amends**: [0981](0981-unpriced-compactor-pause.md), [0525](0525-chat-intelligence-ladder-and-price-table.md)
- **Date**: 2027-01-01

## Context

A *Tree backfill* pauses at a spending cap that the owner confirmed.
The cap read the merged *price table*, where `data/config/model-prices.json` overrides the shipped cards.
An agent can write that file, by mistake or through injected instructions. It could loosen the cap in four ways:

1. A price far too low makes the spend too small.
2. A price for a model Lucidos does not price skips the unpriced pause.
3. A price far too high when the run starts sets a cap many times too large.
4. A price raised during a pause moves the next cap past the figure on the Continue button.

## Decision

1. **The backfill reads shipped cards only.** That covers its estimate, cap, spend, raise and unpriced check (`model_prices::shipped_price_of`). Every other reader keeps the merged table.
2. **A price in the file no longer resumes a paused run.** This replaces a part of decision 3 in ADR 0981. The pause still ends by itself when a model with a shipped price returns.
3. **A reached cap holds until a raise.** A lower recount of the spend does not end the pause. The recorded pause counts only for the cap it names.

## Rationale

The cap is a promise to the owner, so nothing an agent writes may move it.
A file cannot prove who wrote it. The shipped cards are compiled into the engine, so they need no proof.

## Consequences

- A discount or a negotiated rate in the file does not lower the estimate or the count. The dollars shown are then higher than the bill.
- A real price rise counts from the release that ships it. Until then a run can bill more than its cap by the size of the rise.
- A run that was open at the update is counted again once. Calls priced only in the file leave the count, so that run can pass its cap by their cost.
- A run that started on a wrong price in the file keeps its cap, because events are immutable.

## Alternatives considered

- **Never count below the shipped price.** A price set too high in the file would still inflate the cap at the start and at Continue. Closing that needs a second running total.
- **A price only the owner can set.** It needs its own form, event and check for a rare case. "Continue without a cap" already covers a model Lucidos does not price.
- **Make the price file owner-only.** The price check is an agent's job, and no other reader of the file stops spending.
