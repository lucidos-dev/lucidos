import { signal } from '@preact/signals';
import { expect, it } from 'vitest';
import {
  createWorkspaceState, pageSignal, pageState, startWorkspaceEffects, stopWorkspaceEffects, workspaceEffect,
  workspaceMap, workspaceReset, workspaceSet, workspaceSignal, workspaceState,
} from './workspaceState';

it('gives workspace state its first value again and keeps page state', () => {
  let stored = 'from A';
  let live = 'live A';
  workspaceReset(() => { live = `live ${stored}`; });
  const text = workspaceSignal(() => stored);
  const copy = workspaceSignal(() => `${text.peek()}!`);
  const cell = workspaceState<string[]>(() => []);
  const map = workspaceMap<string, number>();
  const set = workspaceSet(() => [stored]);
  const pageText = pageSignal('page');
  const pageCell = pageState(1);
  text.value = 'typed';
  cell.current.push('x');
  map.set('a', 1);
  set.add('b');
  pageText.value = 'kept';
  pageCell.current = 2;

  stored = 'from B';
  createWorkspaceState();

  expect([text.value, copy.value, live]).toEqual(['from B', 'from B!', 'live from B']);
  expect(cell.current).toEqual([]);
  expect(map.size).toBe(0);
  expect([...set]).toEqual(['from B']);
  expect([pageText.value, pageCell.current]).toEqual(['kept', 2]);
});

it('stops effects before the state changes and runs each once after', () => {
  const source = signal(0);
  const seen: string[] = [];
  workspaceEffect(() => {
    const value = source.value;
    seen.push(`run ${value}`);
    return () => { seen.push(`clean ${value}`); };
  });
  stopWorkspaceEffects();
  source.value = 1;
  workspaceEffect(() => { seen.push(`late ${source.value}`); });
  source.value = 2;
  startWorkspaceEffects();
  startWorkspaceEffects();
  expect(seen).toEqual(['run 0', 'clean 0', 'run 2', 'late 2']);
});
