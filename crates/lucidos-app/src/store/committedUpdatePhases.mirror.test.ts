import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import { COMMITTED_UPDATE_PHASES } from './store';

const RUST_RELAY = new URL('../../../lucidos-gateway-releases/src/update_relay.rs', import.meta.url);

describe('committed update phases', () => {
  it('match the phases the gateway relay gives time to complete', () => {
    const rust: string = readFileSync(RUST_RELAY, 'utf8');
    const phases = rust.match(/pub const COMMITTED_PHASES: &\[&str\] = &\[([^\]]+)\];/)?.[1];
    expect(phases?.match(/"[^"]+"/g)?.map(phase => JSON.parse(phase))).toEqual([...COMMITTED_UPDATE_PHASES]);
  });
});
