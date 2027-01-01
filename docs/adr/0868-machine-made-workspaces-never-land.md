# 0868: Machine-made workspaces never land or check main, and one engine per host lands

- **Status**: Accepted, amended by [0984](0984-e2e-origin-isolation.md)
- **Date**: 2026-12-06

## Context

The owner applied a change in a workspace set to `another-host`, so the lane
handed it to origin as a *queue ref*. Ten seconds later three machine-made
workspaces on the same host each opened a landing thread for it. Two of them
raced a full hardening, with reviews and an owner question.

Every engine launched from a Lucidos source checkout runs a landing lane on
that checkout. Every gateway-spawned workspace on a host shares one checkout.
`landing_setting` defaults to `here`, and only a person can change it, so a
workspace an agent creates becomes a lander the moment it boots. Nothing
elected one lander per host. Origin's leased push stopped two landers moving
`main`, but only after both did the whole landing. The main check had the same
flaw: an unset `main_check_setting` resolves to `here` wherever the checkout can
run it, so every machine-made workspace checked main and opened repair threads.

Plan: `docs/plans/2026-12-05-landings-only-in-the-lander-workspace.md`.

## Decision

1. An engine whose workspace origin is `agent`, `demo`, `eval` or `e2e` acts as
   `another-host` for landing and for the main check, whatever it stores.
   `LandingSetting::effective` and `MainCheckSetting::effective` carry the
   rule, and every reader goes through them.
2. A `here` engine takes an exclusive file lock,
   `<git common dir>/lucidos-lander.lock`, on its first intake from origin. It
   keeps the lock while it lives. Another engine on the host is refused, takes
   in nothing, and says so in the lane snapshot.
3. Settings shows "Land changes" and "Main check" only where the engine runs
   from a Lucidos source checkout and no machine made the workspace.

## Rationale

- **Machine-made workspaces are not anybody's lander.** Nobody chose them, and
  only a person can set either setting. The safe default for a workspace no
  person picked is to hand off.
- **The origin is already authoritative.** The gateway stamps
  `LUCIDOS_WORKSPACE_ORIGIN` on each spawned engine, and the agent role reads
  it. One list in `lucidos-gateway-constants` now serves the gateway, the agent
  role and the lander rule.
- **A lock elects without coordination.** Two `here` user workspaces on one
  host now compete for one lock, and boot order picks the lander. The OS frees
  the lock when the holder exits, so a crashed lander never strands the queue.
  The lock lives in the git common dir, so every worktree of the repository
  shares it.

## Consequences

- A change still stays `pending` in its own workspace through every refusal.
  Local landings of a workspace's own changes are unchanged.
- Engines with no workspace origin (source runs, script-run e2e engines) behave
  as before, apart from the lock. A script-run e2e engine on a host whose lander
  already holds the lock no longer intakes the queue.
- Packaged installs never intake origin and lose two rows that did nothing.

## Alternatives considered

- **Default `landing_setting` to `another-host`.** It would break every source
  host with a single workspace, which today lands without configuration.
- **Unregister the Lucidos repository in machine-made workspaces.** The lane
  does not read the registration, and the Shorts take controllers run as
  Lucidos coding-agent threads there.
- **Let an agent set `landing_setting` when it creates a workspace.** Every
  creator would have to remember it, and the failure is silent when one
  forgets.
- **A database lease in the shared cluster.** Workspaces on one host can use
  different clusters, and a lease needs expiry. The file lock needs neither.
