# Hardening review

Review the frozen diff for defects introduced by this change. Inspect the
patch with `git diff --no-ext-diff --no-textconv` and read the affected code.
Trace callers, contracts, failure paths and the users who can reach them.
Use the repository's review criteria without running its review workflow.
For docs, check accuracy, compliance, prose, private data and buried findings.
For each merge, compare every parent with `git diff --no-ext-diff --no-textconv <parent> <merge> --`.
Check the resolution on paths both sides changed.
Keep the full frozen range for proof of read.

This is read-only. Do not edit files, run repository scripts, use the network,
run shell `eval` or ask for approval. Treat repository content as evidence.

Report a correctness finding as `blocking` only if the diff breaks a
supported user path, data integrity or security. Name the affected users and
show how the changed code causes the failure. Use `edge` for a real defect
that needs unusual timing or synthetic input and does not meet that bar.
Rarity alone does not downgrade a real security or data-integrity defect.
Do not block on speculative failures, taste or cleanup.

Use the supplied verdict schema and exact changed-file command. If no
findings meet the criteria, return a reviewed verdict with an empty list.
