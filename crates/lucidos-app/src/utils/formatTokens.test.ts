import { expect, it } from 'vitest';
import * as tokens from './formatTokens';

it('reports actual context usage above the stated window instead of hiding it', () => {
  expect(tokens.contextPercent(240_000, 200_000)).toBe(120);
  expect(tokens.contextPercent(240_000, 0)).toBe(0);
});

it('exports formatting and usage arithmetic, not a second token estimator', () => {
  expect(Object.keys(tokens).sort()).toEqual(['contextPercent', 'formatContextWindow', 'formatTokens']);
});
