import { describe, expect, it } from 'vitest';
import { clampWithin } from './geometry';

describe('clampWithin', () => {
  it('pins an oversized box to the leading edge, keeping its start reachable', () => {
    expect(clampWithin(90, 150, 40, 140, 8)).toBe(48);
  });

  it('clamps a fitting box at either edge without moving one that already fits', () => {
    expect(clampWithin(0, 20, 40, 140, 8)).toBe(48);
    expect(clampWithin(150, 20, 40, 140, 8)).toBe(112);
    expect(clampWithin(90, 20, 40, 140, 8)).toBe(90);
  });
});
