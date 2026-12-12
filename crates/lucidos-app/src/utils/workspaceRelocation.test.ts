import { describe, expect, it } from 'vitest';
import { relocationCardMessage, relocationNote } from './workspaceRelocation';

const stopped = { name: 'Notes', health: 'unhealthy' as const, last_error: 'not started' };
const running = { name: 'Notes', health: 'healthy' as const };

describe('workspace relocation wording', () => {
  it('raises a card naming a stopped workspace and its reason', () => {
    expect(relocationCardMessage({ ...stopped, relocation_pending: true, relocation_skipped: 'disk is full' }))
      .toBe('Workspace "Notes" could not move: disk is full');
  });

  it('raises no card for a running workspace that moves on its next restart', () => {
    expect(relocationCardMessage({ ...running, relocation_pending: true, relocation_skipped: 'a workspace engine is running' }))
      .toBeNull();
  });

  it('raises no card for an unhealthy workspace, whose retry restarts and moves it', () => {
    const unhealthy = { name: 'Notes', health: 'unhealthy' as const, last_error: 'spawn failed' };
    expect(relocationCardMessage({ ...unhealthy, relocation_pending: true, relocation_skipped: 'disk is full' }))
      .toBeNull();
    expect(relocationNote({ ...unhealthy, relocation_pending: true, relocation_skipped: 'disk is full' }))
      .toBe('Could not move: disk is full. It moves on its next restart.');
  });

  it('raises a card for an unfinished move, which only a retry replays', () => {
    const unfinished = {
      name: 'Notes',
      health: 'unhealthy' as const,
      last_error: 'Workspace relocation is unfinished.',
      delete_interrupted: true,
      relocation_pending: true,
      relocation_skipped: 'the database is unavailable',
    };
    expect(relocationCardMessage(unfinished))
      .toBe('Workspace "Notes" could not move: the database is unavailable');
    expect(relocationNote(unfinished)).toBe('Could not move: the database is unavailable.');
  });

  it('raises no card and no note once the workspace moved', () => {
    expect(relocationCardMessage(stopped)).toBeNull();
    expect(relocationNote(stopped)).toBeNull();
  });

  it('notes the reason, and the restart for a running row', () => {
    expect(relocationNote({ ...stopped, relocation_pending: true, relocation_skipped: 'disk is full' }))
      .toBe('Could not move: disk is full.');
    expect(relocationNote({ ...running, relocation_pending: true, relocation_skipped: 'a workspace engine is running' }))
      .toBe('Could not move: a workspace engine is running. It moves on its next restart.');
    expect(relocationNote({ ...running, relocation_pending: true })).toBe('Waiting to move. It moves on its next restart.');
  });
});
