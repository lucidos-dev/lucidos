# 0894: A voice choice needs a complete answer bound to one open card, and only owner words settle permissions

- **Status**: Accepted
- **Date**: 2026-12-12

## Context

The talker can supply an issued option id without the caller naming that option.
Separately, the permission listener observes every spoken row, including a partial
saved at hang-up. Both transports write those rows.

## Decision

Bind each complete answer to the single card open at the first observed speech
signal. Recheck the card before settling. Keep the answer tool for ordinary
questions and use the registered device's words for eligible permissions on both
transports. This narrows ADR 0170 and updates ADR 0205 under ADR 0664.

## Rationale

An id identifies a button. It says nothing about who chose it.
One permission path keeps the device check, judgment and receipt together.
A partial, continuation or historical row carries no authority. A read failure
leaves the card set unknown and blocks work.

## Consequences

The caller can say an exact label. Ordinary questions also accept explicit
option numbers. Yes and no alone only select from an ordinary yes/no pair.
A permission requires the label and an agreeing judgment. Use the screen for
complex labels, ambiguous speech, multiple open cards or screen-only actions.
The provider's transcript cannot establish physical speaker identity.

The device gate can reopen during a pause or after a false onset. Keep the
first card binding until the provider finishes the utterance. If the words
name an option on a newer card, ask the caller to repeat or choose on screen.

## Alternatives considered

Letting the tool and the permission listener race could record different choices
from the same words. Inferring consent from the number of options fails on two
unrelated actions. Removing partial rows loses the caller's history.
