# 0875: Legacy workspace moves record unprovable Claude Code sessions as fresh instead of waiting on owner review; supersedes ADR 0874 §5

- **Status**: Accepted
- **Date**: 2026-12-08
- **Amends**: [ADR 0874](0874-workspace-storage-outside-private-gateway-data.md) (replaces §5 and its "Silently start fresh" alternative)
- **Amended by**: [ADR 0879](0879-relocation-checks-native-resume-per-session.md). A process can prevent a transcript copy but no longer prevents the rename.

## Context

ADR 0874 moves legacy managed workspaces out of private gateway data. Its §5
let a move go ahead without Claude Code resume only after the owner reviewed
the affected threads and confirmed. In practice few workspaces moved:

- Claude Code deletes transcripts after its own retention period.
- Threads from before profile pinning carry no pin to verify.
- Ubuntu's default umask leaves `~/.claude` group-writable, which fails the
  owner check.

Each case refused the automatic move. The review was a menu item on a stopped
picker row, so most owners never saw it, and the workspace stayed behind.

## Decision

The automatic move copies every transcript it can verify, as before. Every
other Claude Code binding is recorded as a fresh session in the workspace's
relocation record, and the move goes ahead. The owner review, its HMAC
confirmation, its endpoints and its picker item are removed. A live process
in the workspace still blocks the move. Every other ADR 0874 check still runs.

A move that cannot happen raises a persistent warning card in the open app,
with the reason and a "Retry move" action. A running legacy workspace moves on
its next restart.

## Rationale

Lucidos events, not the Claude Code transcript, are the record of a thread.
The thread keeps its whole Lucidos history, its worktree and its pending
changes. The original transcript stays where it was. The only loss is the
native session's private context, and the engine already starts a fresh
session when a resume's transcript is missing.

Asking for consent to that loss bought little and cost a lot. The owner cannot
judge a transcript that Lucidos itself cannot read. A workspace left in
private gateway data also keeps the sandbox exceptions ADR 0874 set out to
remove.

## Consequences

- A thread whose transcript could not be proven starts a fresh Claude Code
  session on its next turn. Its Lucidos history is intact.
- The relocation record lists those sessions, so the engine knows not to
  resume them.
- No consent flow exists to keep in step with the move checks.
- A skipped move is visible: the card and a note on the picker row.

## Alternatives considered

- **Keep the owner review, but surface it as a card.** Rejected: it keeps a
  consent step for a loss the owner cannot evaluate, and still blocks
  every workspace whose owner does not answer.
- **Relax the transcript checks.** Rejected: copying a transcript Lucidos
  cannot verify risks resuming the wrong conversation in the wrong account.
  Starting fresh is the safe answer to an unprovable transcript.
- **Move the transcript-less workspace and drop the binding silently.**
  Rejected: without the record, the engine would try to resume a session
  Claude Code cannot find at the new path.
