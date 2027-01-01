import { afterEach, describe, expect, it } from 'vitest';
import {
  _resetComposeSelectionsForTesting,
  clearComposeSelection,
  getComposeSelectionOverride,
  patchComposeSelection,
  pendingComposeSelection,
  resolveCcModel,
  resolveCcReasoningEffort,
  resolveCodingAgent,
  resolveModel,
  resolveReasoningEffort,
  resolveScope,
  seedComposeSelection,
  setComposeSelectionFromServer,
  takePendingComposeSelection,
} from './composeSelections';
import {
  currentModel,
  preferences,
  selectedCodingAgent,
  selectedScope,
} from './store';

afterEach(() => {
  _resetComposeSelectionsForTesting();
  selectedScope.value = { kind: 'lucidos' };
  selectedCodingAgent.value = 'claude-code';
});

describe('resolve* falls back to the current global default', () => {
  it('returns the live global when no override is stored', () => {
    selectedCodingAgent.value = 'codex';
    currentModel.value = 'model-x';
    preferences.value = { status: 'loaded', data: { chat_reasoning_efforts: 'model-x=medium' } };
    expect(resolveCodingAgent('t-1')).toBe('codex');
    expect(resolveModel('t-1')).toBe('model-x');
    expect(resolveReasoningEffort('t-1')).toBe('medium');
    expect(resolveScope('t-1')).toEqual({ kind: 'lucidos' });
  });

  it('treats a null/undefined threadId as "no override"', () => {
    currentModel.value = 'model-y';
    expect(resolveModel(null)).toBe('model-y');
    expect(resolveModel(undefined)).toBe('model-y');
  });
});

describe('resolveScope: real drafts never read the shared selectedScope (no-leak); the no-draft view reads the last-used seed', () => {
  it('a scope-less EXISTING draft resolves the fixed {lucidos} default, NOT selectedScope', () => {
    selectedScope.value = { kind: 'app', appId: 'seed-app' };
    expect(resolveScope('existing-draft')).toEqual({ kind: 'lucidos' });
  });

  it('the no-draft (null) compose view resolves selectedScope (the last-used seed)', () => {
    selectedScope.value = { kind: 'external', repoId: 'seed-repo' };
    expect(resolveScope(null)).toEqual({ kind: 'external', repoId: 'seed-repo' });
    expect(resolveScope(undefined)).toEqual({ kind: 'external', repoId: 'seed-repo' });
  });

  it("a draft's OWN stored scope wins over both the seed and the default", () => {
    selectedScope.value = { kind: 'app', appId: 'seed-app' };
    patchComposeSelection('t-1', { scope: { kind: 'external', repoId: 'r-own' } });
    expect(resolveScope('t-1')).toEqual({ kind: 'external', repoId: 'r-own' });
    patchComposeSelection(null, { scope: { kind: 'app', appId: 'pending-app' } });
    expect(resolveScope(null)).toEqual({ kind: 'app', appId: 'pending-app' });
    expect(resolveScope('t-1')).toEqual({ kind: 'external', repoId: 'r-own' });
  });
});

describe('setComposeSelectionFromServer (DB/SSE hydration)', () => {
  it('REPLACES the local override wholesale (the DB is authoritative)', () => {
    patchComposeSelection('t-1', { model: 'stale', reasoningEffort: 'stale-effort' });
    setComposeSelectionFromServer('t-1', { model: 'fresh', codingAgent: 'codex' });
    expect(getComposeSelectionOverride('t-1')).toEqual({ model: 'fresh', codingAgent: 'codex' });
  });

  it('a null/empty payload clears the local entry (no stored selection)', () => {
    patchComposeSelection('t-1', { model: 'opus' });
    setComposeSelectionFromServer('t-1', null);
    currentModel.value = 'g-model';
    expect(resolveModel('t-1')).toBe('g-model');
    patchComposeSelection('t-2', { model: 'opus' });
    setComposeSelectionFromServer('t-2', {});
    expect(resolveModel('t-2')).toBe('g-model');
  });

  it('hydrating one draft does not touch another', () => {
    patchComposeSelection('a', { model: 'a-model' });
    setComposeSelectionFromServer('b', { model: 'b-model' });
    expect(resolveModel('a')).toBe('a-model');
    expect(resolveModel('b')).toBe('b-model');
  });
});

describe('overrides are per-draft', () => {
  it('an override on one draft does not change another draft', () => {
    currentModel.value = 'default-model';
    patchComposeSelection('t-1', { model: 'opus' });
    expect(resolveModel('t-1')).toBe('opus');
    expect(resolveModel('t-2')).toBe('default-model');
  });

  it('independent scope + coding agent per draft', () => {
    patchComposeSelection('t-1', { scope: { kind: 'external', repoId: 'repo-a' }, codingAgent: 'codex' });
    patchComposeSelection('t-2', { scope: { kind: 'app', appId: 'app-b' } });
    expect(resolveScope('t-1')).toEqual({ kind: 'external', repoId: 'repo-a' });
    expect(resolveCodingAgent('t-1')).toBe('codex');
    expect(resolveScope('t-2')).toEqual({ kind: 'app', appId: 'app-b' });
    expect(resolveCodingAgent('t-2')).toBe('claude-code');
  });
});

describe('editing a draft never writes the globals', () => {
  it('leaves every global default untouched', () => {
    selectedScope.value = { kind: 'lucidos' };
    selectedCodingAgent.value = 'claude-code';
    currentModel.value = 'g-model';
    const account = { status: 'loaded' as const, data: { chat_reasoning_efforts: 'g-model=low' } };
    preferences.value = account;
    patchComposeSelection('t-1', {
      scope: { kind: 'external', repoId: 'repo-a' },
      codingAgent: 'codex',
      model: 'opus',
      reasoningEffort: 'high',
      ccModel: 'sonnet',
      ccReasoningEffort: 'high',
    });
    expect(selectedScope.value).toEqual({ kind: 'lucidos' });
    expect(selectedCodingAgent.value).toBe('claude-code');
    expect(currentModel.value).toBe('g-model');
    expect(preferences.value).toBe(account);
  });
});

describe('resolveCc* is draft-only', () => {
  it('no draft override → null (no pick)', () => {
    expect(resolveCcModel('t-1')).toBeNull();
    expect(resolveCcReasoningEffort('t-1')).toBeNull();
  });

  it('explicit null override → the default pick (null)', () => {
    patchComposeSelection('t-1', { ccModel: null });
    expect(resolveCcModel('t-1')).toBeNull();
  });

  it('an explicit draft override is what resolves', () => {
    patchComposeSelection('t-1', { ccModel: 'sonnet', ccReasoningEffort: 'low' });
    expect(resolveCcModel('t-1')).toBe('sonnet');
    expect(resolveCcReasoningEffort('t-1')).toBe('low');
  });
});

describe('the pending slot (no focused draft) — the leak the bug report is about', () => {
  it('a null-threadId patch writes ONLY the pending slot, never a global', () => {
    selectedScope.value = { kind: 'lucidos' };
    selectedCodingAgent.value = 'claude-code';
    currentModel.value = 'g-model';
    patchComposeSelection(null, {
      scope: { kind: 'external', repoId: 'repo-a' },
      codingAgent: 'codex',
      model: 'opus',
    });
    expect(pendingComposeSelection.value).toMatchObject({
      scope: { kind: 'external', repoId: 'repo-a' },
      codingAgent: 'codex',
      model: 'opus',
    });
    expect(selectedScope.value).toEqual({ kind: 'lucidos' });
    expect(selectedCodingAgent.value).toBe('claude-code');
    expect(currentModel.value).toBe('g-model');
  });

  it('a null-threadId pick does not change what an existing draft resolves', () => {
    selectedCodingAgent.value = 'claude-code';
    expect(resolveCodingAgent('existing')).toBe('claude-code');
    patchComposeSelection(null, { codingAgent: 'codex' });
    expect(resolveCodingAgent('existing')).toBe('claude-code');
    expect(resolveCodingAgent(null)).toBe('codex');
  });

  it('resolvers with a null threadId read the pending slot (?? global)', () => {
    currentModel.value = 'g-model';
    expect(resolveModel(null)).toBe('g-model');
    patchComposeSelection(null, { model: 'opus' });
    expect(resolveModel(null)).toBe('opus');
    expect(getComposeSelectionOverride(null)).toBe(pendingComposeSelection.value);
  });

  it('take + seed transfers the pending pick onto a new draft, then clears pending', () => {
    patchComposeSelection(null, { codingAgent: 'codex', scope: { kind: 'app', appId: 'a' } });
    const taken = takePendingComposeSelection();
    expect(taken).toMatchObject({ codingAgent: 'codex', scope: { kind: 'app', appId: 'a' } });
    expect(pendingComposeSelection.value).toEqual({});
    seedComposeSelection('new-draft', taken);
    expect(resolveCodingAgent('new-draft')).toBe('codex');
    expect(resolveScope('new-draft')).toEqual({ kind: 'app', appId: 'a' });
    expect(getComposeSelectionOverride(null)).toEqual({});
  });

  it('clearComposeSelection(null) empties the pending slot', () => {
    patchComposeSelection(null, { model: 'opus' });
    clearComposeSelection(null);
    expect(pendingComposeSelection.value).toEqual({});
  });

  it('seedComposeSelection is a no-op for an empty transfer (draft keeps defaults)', () => {
    seedComposeSelection('d', {});
    currentModel.value = 'g-model';
    expect(resolveModel('d')).toBe('g-model');
  });
});

describe('clearComposeSelection', () => {
  it('drops the override so resolves return the current default again', () => {
    currentModel.value = 'default-model';
    patchComposeSelection('t-1', { model: 'opus' });
    expect(resolveModel('t-1')).toBe('opus');
    clearComposeSelection('t-1');
    expect(resolveModel('t-1')).toBe('default-model');
  });

  it('a later patch preserves earlier fields', () => {
    patchComposeSelection('t-1', { model: 'opus' });
    patchComposeSelection('t-1', { reasoningEffort: 'high' });
    expect(resolveModel('t-1')).toBe('opus');
    expect(resolveReasoningEffort('t-1')).toBe('high');
  });

  it('switching codingAgent clears previous ccModel and ccReasoningEffort overrides', () => {
    patchComposeSelection('t-1', { codingAgent: 'pi', ccModel: 'gemini-4-neon', ccReasoningEffort: 'medium' });
    patchComposeSelection('t-1', { codingAgent: 'codex' });
    expect(resolveCodingAgent('t-1')).toBe('codex');
    expect(resolveCcModel('t-1')).toBeNull();
    expect(resolveCcReasoningEffort('t-1')).toBeNull();
  });

  it('re-patching the same codingAgent keeps ccModel and ccReasoningEffort', () => {
    patchComposeSelection('t-1', { codingAgent: 'claude-code', ccModel: 'sonnet', ccReasoningEffort: 'high' });
    patchComposeSelection('t-1', { codingAgent: 'claude-code' });
    expect(resolveCcModel('t-1')).toBe('sonnet');
    expect(resolveCcReasoningEffort('t-1')).toBe('high');
  });
});
