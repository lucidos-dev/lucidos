# 0959: The service unit records an instance's data folder and prefix, and everything reads it there

- **Status**: Accepted
- **Date**: 2026-12-29

## Context

`LUCIDOS_GATEWAY_DATA` puts an instance's data outside `<prefix>/<name>`. Only
the launchd plist or systemd unit kept that choice, and nothing read it back. A
bare re-run pointed the service at an empty folder. The command in Settings →
Updates guessed a name and prefix from the folder, and named a second instance.
`uninstall.sh` could not list the instance, and could stop or purge another
folder.

## Decision

**The service unit is the record of an instance's data folder and prefix.** The
installer, the uninstaller, the install scan and the Settings command read it.

- **Folder:** `LUCIDOS_GATEWAY_DATA` on this run, then the unit, then
  `<prefix>/<name>`. `--prefix` moves the runtime only.
- **Prefix:** this run's value, then the unit, then `~/.lucidos`.
- **An unreadable or relative value in the unit stops the run** before it
  changes anything. Naming the value on the run gets past that.
- **A folder has one service.** `install.sh` refuses a folder that another
  instance's service uses, and prints the command that updates that instance.
- **A unit belongs to a prefix** when it runs from that prefix's runtime, or its
  folder is `<prefix>/<name>`. `uninstall.sh` leaves every other unit alone.
- **`--purge` deletes a folder outside the prefix only when
  `LUCIDOS_GATEWAY_DATA` names it.** Otherwise it changes nothing and prints the
  command.
- **`--all --purge` with no instance left keeps the runtime** and says how to
  remove it.

## Rationale

Existing installs already have the unit, so they are fixed at their next re-run
with no migration. A second record could disagree with what the service runs.

Guessing is what lost the data. So a value that cannot be read is a stop, never
a default.

Purge asks for no confirmation. Under the prefix, the folder is one Lucidos
made. A custom folder may hold other files.

## Consequences

- `service_unit_env_value` in `service.sh` and `unit_env_value` in
  `lucidos-installs` parse one format. A test renders units with the shell and
  reads them with both.
- A foreground install has no unit. A bare re-run still needs the variable, and
  the Settings command carries it with `--no-service`.
- After a plain uninstall nothing records a custom folder. The summary prints
  the command that purges it. An `--all --purge` of the remaining instances
  removes the runtime that command needs, so the summary says to run it first.
- Every gateway action that checks peer installs refuses while an installer unit
  names no readable folder. That covers a purge, and creating, moving, deleting
  or restoring a workspace. The error names the unit to repair.
- A peer whose folder or registry is absent, such as on an unmounted disk, does
  not stop those actions. It does stop the gateway from listing or deleting
  unregistered folders and databases, since they may be that peer's (ADR 0620).
- A foreground install on an unmounted disk leaves only a link to a missing or
  empty folder under the prefix. The scan counts that link as a peer, unless
  Lucidos shares a folder of that name between installs.
- A peer folder that fails to read for any other reason, such as on a dead
  network mount, stops every action that checks peers. The error names it.

## Alternatives considered

- **A new file or variable that records the folder.** Existing installs lack it,
  and it can disagree with the unit.
- **Switch silently to the instance that owns the folder.** The run would act on
  a name the user did not give.
- **Purge a custom folder straight away.** One wrong folder is unrecoverable.
