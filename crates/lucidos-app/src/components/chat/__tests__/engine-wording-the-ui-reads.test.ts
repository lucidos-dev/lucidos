import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
import { LEGACY_RESOLUTION_NOTES, PLAIN_RESOLUTION_NOTES, resolvedChoice } from '../PermissionCard';
import { TOOL_CALL_CAP_OPENING } from '../ChatExchange';
import { LEGACY_REENTRY_OPENINGS } from '../../../store/thread-events';


const here = dirname(fileURLToPath(import.meta.url));
const CRATES = resolve(here, '../../../../..');

const engineText = [
  'lucidos-engine/src/engine/agent_permission.rs',
  'lucidos-engine/src/engine/command_permission.rs',
  'lucidos-engine/src/engine/mcp_permission.rs',
  'lucidos-agents-api/src/engine/agent_recovery/has_diff.rs',
  'lucidos-engine/src/engine/event_wait/mod.rs',
  'lucidos-agents-api/src/engine/agentic_loop/helpers.rs',
].map((path) => readFileSync(resolve(CRATES, path), 'utf8')).join('\n');

describe('the engine still writes the words the UI matches on', () => {
  it.each(PLAIN_RESOLUTION_NOTES.map(([opening]) => opening))('a permission reason opening "%s"', (opening) => {
    expect(engineText).toContain(opening);
  });

  it.each(LEGACY_RESOLUTION_NOTES.map(([opening]) => opening))('no longer a reason opening "%s"', (opening) => {
    expect(engineText).not.toContain(opening);
  });

  it.each(LEGACY_REENTRY_OPENINGS.map(([opening]) => opening))('a re-entry opening "%s"', (opening) => {
    expect(engineText).toContain(opening);
  });

  it.each(['agent_permission', 'command_permission', 'mcp_permission'])('marks a Deny written by %s as the user’s choice', (module) => {
    const source = readFileSync(resolve(CRATES, `lucidos-engine/src/engine/${module}.rs`), 'utf8');
    const reason = /\bconst DENIAL_REASON: &str = "([^"]+)";/.exec(source)?.[1];
    expect(reason).toBeTruthy();
    expect(resolvedChoice({ allowed: false, reason })).toBe('deny');
  });

  it('the tool-call cap message', () => {
    expect(engineText).toContain(`[ENGINE-LIMIT] ${TOOL_CALL_CAP_OPENING}`);
  });
});
