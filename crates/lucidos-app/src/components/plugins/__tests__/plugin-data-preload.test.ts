import { describe, it, expect } from 'vitest';
import STARTUP from '../../../store/startup.ts?raw';
import BOOTSTRAP from '../../../store/bootstrapSlices.ts?raw';

describe('startup', () => {
  it('preloads both plugin sources', () => {
    expect(STARTUP).toContain('requestBootstrap()');
    expect(BOOTSTRAP).toContain('plugin_catalog: sliceEntry(pluginCatalogSlice,');
    expect(BOOTSTRAP).toContain('installed_plugins: sliceEntry(installedPluginsSlice,');
  });
});
