import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import { handlerBody, stripComments } from '../__tests__/sourceScan';

const source = (path: string) => stripComments(readFileSync(new URL(path, import.meta.url), 'utf8'));
const rust = (path: string) => source(`../../../../${path}`);

function numberIn(src: string, pattern: RegExp): number {
  const match = pattern.exec(src);
  expect(match, `expected to find ${pattern}`).not.toBeNull();
  return Number(match![1].replace(/_/g, ''));
}

describe('store action contracts with the backend', () => {
  it('lets the page report a capture timeout before the engine gives up waiting', () => {
    const page = handlerBody(source('./apps.ts'), 'export async function captureAppUI(');
    const deadline = numberIn(page, /(?:setTimeout|runTimeout)\([^\n]*deadline exceeded[^\n]*,\s*([\d_]+)\)/);
    const engine = rust('lucidos-engine/src/engine/ports/tools.rs');
    const budget = numberIn(engine, /const CAPTURE_TIMEOUT[^=]*= Duration::from_secs\(([\d_]+)\)/) * 1000;
    expect(deadline).toBeGreaterThan(0);
    expect(deadline).toBeLessThan(budget);
  });

  it('waits the same boot budget as the gateway picker', () => {
    const gateway = rust('lucidos-gateway/src/server.rs');
    const budget = numberIn(gateway, /const BOOT_ESCAPE_BUDGET[^=]*= Duration::from_secs\(([\d_]+)\)/);
    expect(numberIn(source('./connection.ts'), /const START_BOOT_MS = ([\d_]+)/)).toBe(budget * 1000);
  });

  it('still accepts the desktop banner request after the engine has waited for page answers', () => {
    const engine = rust('lucidos-core/src/ports/notifications/mod.rs');
    const deadline = numberIn(engine, /const DEADLINE_MS[^=]*=\s*([\d_]+)/);
    expect(numberIn(source('./native-push.ts'), /const NATIVE_PUSH_STALE_AFTER_MS = ([\d_]+)/))
      .toBeGreaterThanOrEqual(deadline);
  });

  it('refreshes Backup settings for the keys registered by the engine', () => {
    const catalog = rust('lucidos-store/src/core/preference_catalog.rs');
    const engine = [...catalog.matchAll(/key: "(backup_(?:provider|schedule|retention))"/g)].map(([, key]) => key).sort();
    const client = /const BACKUP_PREFERENCE_KEYS = new Set\(\[([^\]]+)\]\)/.exec(source('./thread-sync.ts'))?.[1] ?? '';
    const listenedFor = [...client.matchAll(/['"]([^'"]+)['"]/g)].map(([, key]) => key).sort();
    expect(engine).toHaveLength(3);
    expect(listenedFor).toEqual(engine);
  });

  it('uses the same complete notification projection for list rows and detail', () => {
    const store = rust('lucidos-core/src/ports/notifications/store.rs');
    for (const method of ['get_filtered', 'get_by_id']) {
      const body = handlerBody(store, `pub async fn ${method}(`);
      expect(body).toMatch(/query_as::<_, Notification>\(/);
      expect(body).toMatch(/"SELECT \* FROM \(\{\}\) s /);
      expect(body).toContain('select_as_read_by("$1")');
    }
  });
});

describe('store action entry points', () => {
  it('lets the Settings deep link warm its reads even when Settings Home did not mount', () => {
    expect(source('../../components/settings/SettingsView.tsx')).toContain('useEffect(warmSettingsReads, [])');
  });

  it('listens in document capture so scroll in any pane can update what is seen', () => {
    const watch = handlerBody(source('./seen-target.ts'), 'export function installSeenTargetWatch(');
    expect(watch).toMatch(/document\.addEventListener\('scroll',\s*scheduleResample,\s*\{[^}]*capture:\s*true/);
  });

  it('keeps the provider health probe independent of the connection action', () => {
    expect(source('./entityReferences.ts')).not.toMatch(/['"][^'"]*\/connection['"]/);
    expect(source('./connection.ts')).toMatch(/llmConfigured\.value\s*=\s*health\.llm_configured\s*!==\s*false/);
  });

  it('clears stale thread focus without swiping away from the visible pane', () => {
    const view = source('../../components/chat/ThreadView.tsx');
    const cleanup = [...view.matchAll(/\bunfocusThread\(([^)]*)\)/g)].map(([, args]) => args.trim());
    expect(cleanup).toEqual(['{ revealPane: false }']);
  });

  it('keeps the light find request module independent of the find bar', () => {
    expect(source('./find-request.ts')).not.toMatch(/['"][^'"]*\/find-bar['"]/);
  });
});
