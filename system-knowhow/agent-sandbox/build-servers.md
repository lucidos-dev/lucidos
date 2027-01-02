---
name: Agent sandbox, Build servers
description: Part of Agent sandbox. Its index lists the sections it covers.
---

One part of `system-knowhow/agent-sandbox`, which lists every part.

## Build servers

**Rust builds.** With `sccache` installed, sandboxed coding agents share one
sccache server. Lucidos starts it, since it writes into the worktree of each
build. Compile through the `RUSTC_WRAPPER` you were given. It names a wrapper
in `~/.lucidos/compile-server/` that compiles without the cache when no server
runs. Never run `sccache --start-server` yourself.

The server can write every worktree, and no other folder of a workspace. So a
build with its output elsewhere in a workspace fails with "Permission denied".
Run that build with `RUSTC_WRAPPER=` set empty.

The server cannot see your private scratch. The wrapper therefore skips it when
the source, the output or the working folder is under `$TMPDIR`. C code skips it
too. An agent whose owner turned the sandbox off always builds without it.

**Other build tools with a server** may fail the same way. Such a server keeps
the sandbox of the thread that started it, so it cannot write your worktree.
Start the build without a shared server, such as `./gradlew --no-daemon` or
`dotnet build --disable-build-servers`.
