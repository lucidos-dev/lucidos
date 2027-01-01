---
name: Agent sandbox, Only on macOS
description: Part of Agent sandbox. Its index lists the sections it covers.
---

One part of `system-knowhow/agent-sandbox`, which lists every part.

## Only on macOS

Folders above a reopened folder keep their own metadata readable, including
any hidden root on that path. This lets `realpath` and framework Python
launchers resolve workspace paths. Each grant covers one folder, never its
contents or extended attributes. Listings and hidden files stay denied.
Hidden roots with no reopened folder inside gain no access.

A seatbelt cannot nest under one that denies anything. So nothing inside the
sandbox can run `sandbox-exec`:

- Claude Code's own sandbox (`sandbox.enabled`) is forced off for the
  session, whatever the user settings say.
- `codex` run as a tool must pass `--sandbox danger-full-access`.
- A SwiftPM manifest build needs `--disable-sandbox`.
- The confinement tests cannot run in place. See `system-knowhow/agent-sandbox.md` § Confinement tests.

Playwright's headless Chromium still runs. Browser e2e is not affected.

### `ps` and `top`

macOS ships both setuid, and the sandbox refuses a setuid binary
(`ps: Operation not permitted`). So the engine puts a `ps` first on `PATH`
that runs `lucidos ps`, a stand-in over the kernel's process table. It takes
the options agents type (`ps aux`, `ps -ef`, `ps -o pid,ppid,command -p <pid>`).
It never guesses: where macOS hides a fact from an unprivileged reader, such as
another user's command line, it prints `(comm)`, `0` or `?`. An unsupported
option exits 2. `system-knowhow/lucidos-cli/subcommands-6.md` § `lucidos ps` lists what it
supports.

- `pgrep` and `lsof` are not setuid and work unchanged.
- There is no `top`. Use `ps -o pid,%cpu,rss,command`.
- `env -i` and an absolute `/bin/ps` skip `PATH`, so they still fail.
- A login shell (`zsh -l`) still fails: macOS `path_helper` puts `/bin` first.
  So a sandboxed Codex session runs its commands without a login shell, and
  your `~/.zprofile` does not load there.
- The stand-in exists only under the sandbox on macOS. With the owner's
  opt-out, and on Linux, `ps` is the system one.
