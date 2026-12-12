import { describe, expect, it } from 'vitest';
import { PREFERENCE_CATALOG } from '@lucidos/preference-catalog';
import { mainCheckSettingOptions } from './MainCheckSettingSection';

describe('main-check setting picker', () => {
  it('offers exactly the catalog values', () => {
    expect(mainCheckSettingOptions().map((o) => o.value)).toEqual([...PREFERENCE_CATALOG.main_check_setting.values]);
  });
});
