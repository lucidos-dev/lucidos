# 0984: E2E engines stay isolated from origin, follow-main, and the lander lock while keeping their human database role.

- **Status**: Accepted
- **Date**: 2026-12-31
- **Amends**: [0868](0868-machine-made-workspaces-never-land.md)

## Context

Script-run e2e engines boot from the Lucidos source checkout without setting `LUCIDOS_WORKSPACE_ORIGIN`.
Under ADR 0868, those engines resolved `landing_setting` to `here`, took the host lander lock, and read origin.
When an e2e engine ran while the real lander restarted, it stole the lock and disrupted remote landing batches.
Even `e2e`-origin workspaces still spawned `follow_main` and could touch origin unless blocked across all origin paths.

## Decision

1. Treat an engine as origin-isolated when `LUCIDOS_E2E_ISOLATE_ORIGIN=1`, compiled with `e2e-test-hooks`, or `LUCIDOS_WORKSPACE_ORIGIN=e2e`.
2. Export `LUCIDOS_E2E_ISOLATE_ORIGIN=1` in `scripts/lib/e2e.sh` without setting `LUCIDOS_WORKSPACE_ORIGIN`.
3. Skip `follow_main` and every landing-lane origin read, origin write, and lander-lock acquisition when origin-isolated.

## Rationale

- **Origin isolation stays separate from database role selection.**
  Setting `LUCIDOS_WORKSPACE_ORIGIN=e2e` would change `agent_role` provisioning and stop script-run e2e tests from exercising the human role (ADRs 0481 and 0760).
- **One predicate covers every origin surface.**
  Checking `origin_isolated()` in `landing_lane` and `should_spawn_follow_main` prevents e2e engines from reaching origin or competing for `lucidos-lander.lock`.
- **Non-e2e workspaces keep handoff behavior.**
  Real `another-host`, `agent`, `demo`, and `eval` workspaces still push queue refs and read landing results on origin.

## Consequences

- Script-run e2e engines perform zero origin fetches, zero origin pushes, and zero lander-lock acquisitions while still testing local changes and the human database role.
- `e2e`-origin workspaces created by a gateway stay isolated from origin as well.
- Any new origin-touching background worker in the engine must honor `origin_isolated()`.

## Alternatives considered

- **Set `LUCIDOS_WORKSPACE_ORIGIN=e2e` in `scripts/lib/e2e.sh`.**
  This breaks human agent-role coverage in script-run e2e tests because `agent_role` branches on workspace origin.
- **Keep an external `flock` wrapper around e2e scripts.**
  A host wrapper does not protect other machines or contributors and cannot stop `follow_main` from fetching origin.
