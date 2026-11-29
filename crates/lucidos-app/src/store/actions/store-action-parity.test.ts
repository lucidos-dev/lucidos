import { expect, it } from 'vitest';
import catalog from '../../../../lucidos-core/src/core/preference_catalog.rs?raw';
import providerPreferences from '../../../../lucidos-core/src/llm/provider_preferences.rs?raw';
import previewModal from './filePreviewModal.ts?raw';
import navigation from './navigation-request.ts?raw';
import toast from './in-app-notification-toast.ts?raw';
import restore from './restore-snapshot.ts?raw';
import { PROVIDER_PREFERENCE_KEYS } from './entityReferences';
import { handlerBody, stripComments } from '../__tests__/sourceScan';

it('re-probes health for exactly the preferences that rebuild providers in Rust', () => {
  const source = stripComments(providerPreferences);
  const entries = (name: string) => {
    const list = source.match(new RegExp(`const ${name}:[^=]+?=\\s*\\[([^;]+)\\];`))?.[1];
    expect(list, name).toBeDefined();
    return list!.trim().split(',').map((entry) => entry.trim()).filter(Boolean);
  };
  const switches = entries('PROVIDER_ENABLED_SWITCHES');
  const names = entries('PROVIDER_PREFERENCE_KEYS').map((entry) => {
    const switchIndex = entry.match(/^PROVIDER_ENABLED_SWITCHES\[(\d+)\]\.key\(\)$/)?.[1];
    const name = switchIndex === undefined ? entry.match(/^prefs::(\w+)\.key\(\)$/)?.[1]
      : switches[Number(switchIndex)]?.match(/^&prefs::(\w+)$/)?.[1];
    expect(name, entry).toBeDefined();
    return name!;
  });
  const keys = names.map((name) => {
    const spec = handlerBody(catalog, `pub const ${name}:`);
    const key = /^\s*key:\s*"([^"]+)"/m.exec(spec)?.[1];
    expect(key, name).toBeDefined();
    return key!;
  });
  expect([...PROVIDER_PREFERENCE_KEYS].sort()).toEqual(keys.sort());
});

it('routes both ways of opening a file through the same locator and line-range rules', () => {
  expect(handlerBody(previewModal, 'export function openFilePreviewModal('))
    .toMatch(/\bresolveFileTarget\(request\.file_path,\s*request\.line,\s*request\.line_end,\s*'file'\)/);
  const dispatch = handlerBody(navigation, '): Promise<unknown> | void');
  expect(handlerBody(dispatch, "case 'file':"))
    .toMatch(/\{\s*path:\s*filePath,\s*range\s*\}\s*=\s*resolveFileTarget\(nav\.file_path,\s*nav\.line,\s*nav\.line_end\)/);
  for (const caller of [previewModal, navigation]) {
    expect(stripComments(caller)).toMatch(/import\s*\{\s*resolveFileTarget\s*\}\s*from '\.\/fileTarget';/);
  }
});

it('keeps notification toast reads out of the thread-sync import cycle', () => {
  expect(stripComments(toast)).not.toMatch(/\bfrom\s+['"][^'"]*\/thread-sync(?:\.ts)?['"]/);
});

it('dispatches the restore request without an asynchronous gap after checking generation', () => {
  const body = handlerBody(restore, '>): Promise<void>');
  expect(body).toMatch(/\bcheckGeneration\(\);\s*submitted\s*=\s*true;\s*const response\s*=\s*await mutatingFetch\(/);
});
