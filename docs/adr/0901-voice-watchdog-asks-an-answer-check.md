# 0901: The voice watchdog keeps silence as its trigger and asks an answer check before it acts

- **Status**: Accepted
- **Date**: 2026-12-15

Narrows ADR 0185. Its trigger stands. What changes is what the watchdog does
when the trigger fires.

## Context

ADR 0185 hands a caller's words to the doer when the talker leaves them
unanswered for six seconds, and tells the caller so. A call showed the cost of
that rule: the caller sighed after an answered question, the transcriber wrote
` [sigh`, and six seconds later the caller saw "The voice is not answering".
The talker had rightly said nothing.

The plan is `docs/plans/2026-12-15-voice-false-toast-and-brief-sound-cuts.md`.

## Decision

Silence stays the trigger. When the bound expires with spoken words held, the
call asks a model judgment, the *answer check*, whether those words need an
answer. Only a finite probability below 0.2 holds them back. Anything else,
including an error, a timeout or an unreadable answer, runs ADR 0185's
handover. The caller waits at most three seconds for the verdict.

A closed transcriber tag such as `[sigh]` is never words, so it never arms the
bound. That part is certain and needs no model.

## Rationale

- **No provider separates words from sounds.** GPT-Live-1 sends output audio,
  talker words, caller words, a delegation and an error. It has no
  transcription settings and no turn end (ADR 0181). Realtime's transcript is
  plain text too. The bracket in the text is the only syntactic signal.
- **No provider reports its own failure to answer.** A muted GPT-Live-1 talker
  and a talker that rightly ignores a sigh both look like silence. Silence is
  therefore still the only trigger, as ADR 0185 found.
- **Meaning needs a judgment, not a rule.** "Hmm", a laugh, an unclosed tag and
  a filler word in any language all need the same question answered. Only a
  model answers it across languages and transcriber styles.
- **It fails toward answering.** A false "nothing to answer" leaves a real
  question in silence, which is the outcome ADR 0185 exists to prevent. So
  every doubt hands the words over, and the bar sits far below even odds.

## Consequences

- A caller whose real question the model wrongly judges as sound hears silence
  and sees no notice. The threshold keeps that rare.
- A real not-answering notice comes up to three seconds later, about nine
  seconds after the words at most.
- The check runs only at the bound, so a working call rarely pays for it.
- The check has its own purpose, judgment site, preferences and Settings row,
  like every other judgment.

## Alternatives considered

- **Hide a short unclosed trailing tag.** The first fix hid an unclosed bracket
  of up to 24 characters. It hid real words: `[sigh no` lost the "no". Any
  length or word-count cut is a guess about a transcriber nobody controls.
  Rejected by the user after the first hardening review.
- **Wait for a provider signal.** No provider sends one. GPT-Live-1 has no turn
  end and no failure frame, so there is nothing to wait for.
- **Judge every utterance.** A model call per delta adds latency and cost to
  every turn. Rows, the floor and the bound stay syntactic.
- **Drop the watchdog.** It is the only net under a muted talker (ADR 0185).
