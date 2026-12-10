// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import {
  armCancelSettle,
  isCancelSettling,
  computePromptEscapeAction,
  CANCEL_SETTLE_MS,
} from '../prompt-input-helpers';

const here: string = dirname(fileURLToPath(import.meta.url));
const promptInputSource = readFileSync(resolve(here, '../PromptInput.tsx'), 'utf8');

describe('post-submit cancel settle window', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.runOnlyPendingTimers(); vi.useRealTimers(); });

  it('is not settling before any submit — a fresh question keeps an immediately-usable Cancel', () => {
    expect(isCancelSettling(1_000)).toBe(false);
  });

  it('settles the instant a constructive submit fires and clears after the window', () => {
    armCancelSettle(1_000);
    expect(isCancelSettling(1_000)).toBe(true);
    expect(isCancelSettling(1_000 + CANCEL_SETTLE_MS - 1)).toBe(true);
    expect(isCancelSettling(1_000 + CANCEL_SETTLE_MS)).toBe(false);
  });

  it('re-arming a later submit extends the window from that latest submit', () => {
    armCancelSettle(1_000);
    armCancelSettle(1_500);
    expect(isCancelSettling(1_000 + CANCEL_SETTLE_MS + 1)).toBe(true);
    expect(isCancelSettling(1_500 + CANCEL_SETTLE_MS)).toBe(false);
  });

  it('the live timer re-enables the button by flipping the signal back off', () => {
    armCancelSettle(Date.now());
    expect(isCancelSettling()).toBe(true);
    vi.advanceTimersByTime(CANCEL_SETTLE_MS);
    expect(isCancelSettling()).toBe(false);
  });
});

describe('what Escape does in the prompt', () => {
  it('blurs by default and never cancels a running turn or pending question', () => {
    expect(computePromptEscapeAction(false)).toBe('blur');
  });

  it('leaves side-question mode when active', () => {
    expect(computePromptEscapeAction(true)).toBe('leave-side-question');
  });

  it('PromptInput Escape handler never calls cancelExchangeForTarget', () => {
    const escapeBlock = promptInputSource.match(/if\s*\(e\.key === 'Escape'\)\s*\{[\s\S]*?return;\s*\}/);
    expect(escapeBlock).not.toBeNull();
    expect(escapeBlock?.[0]).not.toContain('cancelExchangeForTarget');
  });
});
