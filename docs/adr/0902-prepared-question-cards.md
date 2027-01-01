# 0902: A prepared question card stores the copy and option events; the native question tool owns the wait

- **Status**: Accepted
- **Date**: 2026-12-15

## Context

A repository flow can bind a domain event to one of a question card's options.
Asking from a shell command put the user's decision on the shell tool's timer.
Claude Code could stop waiting while Lucidos still showed the question.

## Decision

`lucidos prepare-question` records the full card on the attested agent thread
and returns its id. The agent passes only that id as the text of a native
question call. The engine resolves it on the same thread and runs the ordinary
card gate and answer path on the stored question and options.

## Rationale

Preparing a card does not occupy the card slot or park the thread. One native
call can claim the id when it first posts or queues the card. A replay of that
call can read its answer, but a different call cannot reuse the id. A verified
device pick records the answer and the selected option's event together.

The gate exempts only a tool result consisting of the card id. It does not
infer a card from shell command text. This lets the gate judge the same words
the user will see, including any artifact the card links.

## Consequences

Claude Code, Codex, Copilot, Pi and chat keep their native wait and late-answer
behavior. The Claude Code hook returns the tool's own input, with the answer
keyed by the card id. The stored card and its option events stay in the engine.
Claude Code validates a hook's input after the user answers. Returning the
stored card there discarded the answer when its text was too long. A standalone script cannot ask on its own.
The CLI spelling that used to do both steps refuses with migration guidance
for one release.

## Alternatives considered

- Extend the shell timeout. This still puts a human decision on a process timer
  and leaves the shell and native tools with different recovery paths.
- Exempt shell commands by name. Shell text is not evidence that a command
  prepared the card being asked. The exact returned id ties the exemption to
  the card instead.
