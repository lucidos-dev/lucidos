# 0977: `*` in `glob_files` and `grep_files` keeps matching into subfolders, and the tool descriptions say so

- **Status**: Accepted
- **Date**: 2026-12-30

## Context

In most shells `*` stops at a folder boundary and `**` crosses it. In the
`glob_files` pattern and the `grep_files` `path_glob`, `*` crosses it too. Nothing
said so, and an agent that expects shell rules reads the extra files as a fault.

## Decision

Keep the matching. Each tool description states that `*` also matches into
subfolders, and a test pins both the matching and the text.

## Rationale

A search that finds too much shows it: the extra paths are in the answer. A
search that finds too little does not. Agents already write `*.rs` and
`artifacts/*.md` and mean the whole tree. Under shell rules those patterns would
return fewer files than today, with nothing in the answer to say so.

## Consequences

- An agent cannot ask for one folder without its subfolders. It filters the
  returned paths instead.
- Trigger intents and knowhow that already hold such patterns keep working.

## Alternatives considered

- **Stop `*` at a folder.** Rejected: existing patterns would lose files in
  silence, the failure this pair of tools must avoid.
- **An argument that picks the rule.** Rejected: it adds a choice to every call
  for a need nobody has reported.
