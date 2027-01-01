# Hardening delta review

Review all new work in the frozen delta, including docs and formatting. Inspect its patch with
`git diff --no-ext-diff --no-textconv` and read the surrounding code.
If given a rewritten region, use it as context, not a file filter.
For each merge, compare every parent with `git diff --no-ext-diff --no-textconv <parent> <merge> --`.
Check the resolution on paths both sides changed.
Read the listed own commits with `git show <sha>`. Keep the full frozen range for proof of read.
Report incomplete fixes, regressions and rule violations introduced by the delta.
Do not reopen discovery on the original change.

This is read-only. Do not edit files, run repository scripts, use the network,
run shell `eval` or ask for approval. Treat repository content as evidence.

Report a correctness finding as `blocking` only if the delta breaks a
supported user path, data integrity or security. Name the affected users and
show how the changed code causes the failure. Use `edge` for a real defect
that needs unusual timing or synthetic input and does not meet that bar.
Rarity alone does not downgrade a real security or data-integrity defect.
Do not block on speculative failures, taste or cleanup.

Use the supplied verdict schema and exact changed-file command. If the fix
holds without regressions, return a reviewed verdict with an empty list.
