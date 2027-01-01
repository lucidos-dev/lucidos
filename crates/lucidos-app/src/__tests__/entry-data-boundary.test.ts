import { expect, it } from 'vitest';
import { chainTo, srcPath, staticGraph } from './staticImportGraph';

const entry = staticGraph(srcPath('main.tsx'));

it('keeps event ingestion and startup recovery available before the shell', () => {
  expect(entry.has(srcPath('store/thread-events/apply-event.ts'))).toBe(true);
  expect(entry.has(srcPath('store/actions/restartState.ts'))).toBe(true);
});

it.each([
  'store/activeExchanges.ts',
  'store/thread-events/exchange-grouping.ts',
  'store/actions/event-navigation.ts',
  'store/actions/chat-changes.ts',
  'store/actions/menuReads.ts',
  'store/actions/triggers.ts',
  'store/actions/plugin-marketplaces.ts',
])('keeps %s outside the static entry graph', module => {
  const path = srcPath(module);
  expect(entry.has(path), chainTo(entry, path)).toBe(false);
});
