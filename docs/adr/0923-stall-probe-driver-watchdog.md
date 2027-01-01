# 0923: The stall probe rescues an orphaned Tokio driver with a no-op spawn

- **Status**: Accepted
- **Date**: 2026-12-22

## Context

The engine logged Tokio starvation stalls of 10 to 16 seconds. Client
requests then hit their 10 s timeout. In Tokio 1.49, idle workers park on a
condvar with no timeout, and exactly one worker parks on the I/O and timer
driver. When that worker wakes with one runnable task, it notifies nobody and
polls the task. Until the poll returns, nobody turns the driver. Every socket
and timer in the process waits for the longest poll.

## Decision

The stall probe's OS heartbeat thread spawns one no-op task onto the runtime
when no Tokio tick has landed for 700 ms. At most one kick is outstanding.
The engine runtime always has at least two workers, so an idle worker exists
to wake.

## Rationale

A remote spawn unparks an idle worker. That worker runs the no-op, then parks
again and finds the driver lock free, so it turns the driver. Timers and I/O
resume within about a second while the long poll runs on. The fix covers
every long poll, present or future, without knowing which code is slow.

The probe still logs the late heartbeat, now with `rescued=true`. It also logs
a worker that stayed unparked for about a second, so long polls stay visible
and can be removed at their source.

## Consequences

A long poll no longer freezes the whole engine, only its own task and that
worker. The watchdog costs nothing while the heartbeat is on time. A process
pause is not starvation, so the OS thread never kicks after its own sleep gap.
An invalid `TOKIO_WORKER_THREADS` now falls back to available parallelism
instead of panicking at startup. An override below two is raised to two.

## Alternatives considered

- **`tokio_unstable` metrics or hooks.** They need an unstable build flag for
  every crate, and give no rescue, only better diagnosis.
- **`disable_lifo_slot`.** It is unstable, and the orphaned driver comes from
  the park logic, not from the LIFO slot.
- **A different runtime or a driver thread of our own.** That is a large
  rewrite for a problem a single spawn solves.
- **Only removing the slow polls.** We do that too, but the next slow poll
  would freeze the engine again.
