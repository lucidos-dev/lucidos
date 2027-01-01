import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
import { JUDGE_CLEARED_OPENING, LEGACY_RESOLUTION_NOTES, PLAIN_RESOLUTION_NOTES, resolvedChoice } from '../PermissionCard';
import { TOOL_CALL_CAP_OPENING } from '../ChatExchange';
import { LEGACY_REENTRY_OPENINGS } from '../../../store/thread-events';


const here = dirname(fileURLToPath(import.meta.url));
const CRATES = resolve(here, '../../../../..');

const engineText = [
  'lucidos-core/src/ports/guard.rs',
  'lucidos-guard/src/engine/agent_permission.rs',
  'lucidos-guard/src/engine/command_permission.rs',
  'lucidos-guard/src/engine/mcp_permission.rs',
  'lucidos-agent-loop/src/engine/agent_recovery/has_diff.rs',
  'lucidos-event-wait/src/engine/event_wait/mod.rs',
  'lucidos-agent-loop/src/engine/agentic_loop/helpers.rs',
].map((path) => readFileSync(resolve(CRATES, path), 'utf8')).join('\n');

describe('the engine still writes the words the UI matches on', () => {
  it.each(PLAIN_RESOLUTION_NOTES.map(([opening]) => opening))('a permission reason opening "%s"', (opening) => {
    expect(engineText).toContain(opening);
  });

  it('the opening of a reason the judge wrote after a judge change', () => {
    expect(engineText).toContain(`"${JUDGE_CLEARED_OPENING}{judge}"`);
  });

  it.each(LEGACY_RESOLUTION_NOTES.map(([opening]) => opening))('no longer a reason opening "%s"', (opening) => {
    expect(engineText).not.toContain(opening);
  });

  it.each(LEGACY_REENTRY_OPENINGS.map(([opening]) => opening))('a re-entry opening "%s"', (opening) => {
    expect(engineText).toContain(opening);
  });

  it.each(['agent_permission', 'command_permission', 'mcp_permission'])('marks a Deny written by %s as the user’s choice', (module) => {
    const moduleSource = readFileSync(resolve(CRATES, `lucidos-guard/src/engine/${module}.rs`), 'utf8');
    const guardSource = readFileSync(resolve(CRATES, 'lucidos-core/src/ports/guard.rs'), 'utf8');
    const reason =
      /\bconst DENIAL_REASON: &str = "([^"]+)";/.exec(moduleSource)?.[1]
      ?? (/\bDENIAL_REASON\b/.test(moduleSource)
        ? /\bconst DENIAL_REASON: &str = "([^"]+)";/.exec(guardSource)?.[1]
        : undefined);
    expect(reason).toBeTruthy();
    expect(resolvedChoice({ allowed: false, reason })).toBe('deny');
  });

  it('the tool-call cap message', () => {
    expect(engineText).toContain(`[ENGINE-LIMIT] ${TOOL_CALL_CAP_OPENING}`);
  });
});
