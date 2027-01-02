# 0873: Source switches start engine teardown before the gateway reloads

- **Status**: Accepted
- **Date**: 2026-12-07
- **Amends**: [ADR 0461](0461-dev-window-restarts-with-the-switch.md)

## Context

A source switch with a gateway update waited for the new gateway to adopt the
workspace's old engine. Only then did it request engine shutdown and start the
replacement. Gateway startup and engine teardown can overlap.

## Decision

The old gateway posts the restart intent, validates the scheduled reload, then
signals the running engine under the reload lock. It hands the workspace to the
new image as a respawn. The new image spawns the replacement on the registered
port after recovery has identified active snapshot restores. It excludes the
workspace from boot adoption. The engine owner lock orders the two engines.

The old image passes the drain PIDs and signal time across exec so the new
image can resume bounded reaping. Stop cancels the spawn and keeps that drain
record for the reaper. If exec fails, the old image keeps its reaper and starts
the replacement itself. Both paths keep the original restart timestamps.
The gateway rejects another reload while an engine handover or reaper is
active. The operator can retry after the work completes.

## Rationale

The restart intent reaches the engine before the shutdown signal, preserving
the device actor for thread recovery. Starting the replacement before the boot
adoption pass removes that pass from the switch's critical path.

## Consequences

The fast path applies to running workspaces on macOS and Linux source installs
when a newer gateway is available. An older gateway handing over a restart and
an explicit reload requesting a restart still use adoption first. The packaged
app continues to move through its updater.

## Alternatives considered

Waiting for the old engine to release its lock before spawning serializes
teardown and process startup. The replacement already waits on that lock.
