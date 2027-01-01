---
name: Orchestrating Sub-Threads, Who Reads a Child's Result
description: Part of Orchestrating Sub-Threads. How a child's brief names who reads its result, and which wake mode fits. Holds the brief for a batch that ends in one report.
---

One part of `system-knowhow/orchestrating-sub-threads`, which covers the wake modes.

## Who reads a child's result

**The wake mode says when you hear. The child's brief says who reads.** Name the
reader in every child's prompt. A `no-wake` child goes by it when it decides
whether *Review* lists its thread. Naming nobody means an answer is listed, so a
large batch with no named reader puts one row per child in Review.

A `no-wake` report wakes nobody. So pick the two together:

| The user | Spawn | Say in the prompt |
|---|---|---|
| Waits for this one answer | `relation: "top"`, or a `no-wake` child | "The user reads this thread" |
| Waits for your answer, built on this | `wake`, or `wake-when-all-done` for several | "Report to me" |
| Waits for nothing, and you look at it on your next turn | `no-wake` | "Report to me" |

**A batch you manage ends in one report.** Spawn its children with
`wake_mode: "wake-when-all-done"` and this text in each prompt:

```text
Report to me, your parent thread. I combine this batch and report to the user.
A routine result, "nothing found" included, needs no read from the user.
Ask for a read only if the task failed, you found a gap the user must know
about, or only the user can settle something.
```

The last report wakes you. Combine them, write one reply, and ask for that to be
read. For a long run, such as overnight checks, start one `wake` child that
spawns and combines the rest. You then wake once.

What a child told "report to me" does with its result:

| It ends with | Read request | Why |
|---|---|---|
| "No issue found" | no | A finished check. You report it. |
| "Nothing useful to publish" | no | A negative finding is a routine result. |
| "Two of five sources were unavailable. The other three agree" | no | A limit on a finished result. The report states it. |
| "The page returned 403, so I could not check it" | yes | The task failed. |
| "The account needs the owner to sign in again" | yes | Only the user can do it. |
| An open question or permission card | no | Blocked lists it. |
| An answer to the user, who wrote in the child | as usual | That reply is the user's. |

- **Your latest word wins.** If you named yourself and the user turns out to
  wait, send the child "The user reads this thread" with
  `follow_up_child_thread`.
- **A turn the user opens in the child is the user's.** Your next follow-up goes
  by the reader you named again.
- **This is guidance.** The child's agent decides, and the engine enforces
  nothing. A wrong yes adds a Review row. A wrong no leaves the result in your
  filed reports, which you read on your next turn. Why: ADR 0942.
