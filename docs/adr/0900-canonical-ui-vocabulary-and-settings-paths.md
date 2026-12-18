# 0900: Keep drawer and notification copy, agent capabilities, and Settings paths aligned with the UI

- **Status**: Accepted
- **Date**: 2026-12-15

## Context

The Archive tooltip referred to a section the drawer did not have. Similar drift affected notification copy, coding-agent help, and Settings directions.

## Decision

Use the shipped UI labels in user-facing copy and the glossary. Describe coding-agent support from the driver capabilities, not from a list written when fewer backends shipped.

## Rationale

**Current** is a drawer section, not the whole unarchived state. Unarchived threads can also appear in **Pinned**, **On hold**, or custom folders.
**Move to Current** restores archived threads. **Resume** lifts a hold.

The **Notifications panel** lists notifications and the **notification detail** shows one. **Diagnostic inbox** and IMAP `INBOX` name different things.

Claude Code, Codex, Pi and Copilot share common Lucidos controls. Some capabilities, such as mid-turn steering and cache keep-alive, differ by backend. Check the drivers before describing a capability as shared.

## Consequences

- Write Settings breadcrumbs with `→` and use the exact page labels. The reference gate checks shipped knowhow and static source text against the Settings search index.
- The retired-term gate rejects specific stale phrases without changing existing database values, wire names or internal identifiers.
- A search test checks the coding-agent Settings keywords against the agent catalog. Review checks driver-specific claims that the vocabulary gate cannot verify.

## Alternatives considered

- Rename the stored values and event tags too. This would break clients without making UI labels any more accurate.
- Ban the word inbox everywhere. This would reject real mail and diagnostic surfaces, as well as compatible identifiers.
- Keep the guidance in the glossary only. It cannot detect stale links or missing search terms when engineering changes the UI.
