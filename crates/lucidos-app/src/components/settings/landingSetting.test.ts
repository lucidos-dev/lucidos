import { afterEach, describe, expect, it } from 'vitest';
import { PREFERENCE_CATALOG } from '@lucidos/preference-catalog';
import { preferences } from '../../store/store';
import { currentLandingSetting } from '../../store/actions/preferences';
import { LANDING_SETTING_OPTIONS } from './LandingSettingSection';
import { shownSetting } from './shownSetting';

describe('landing setting picker', () => {
  afterEach(() => {
    preferences.value = { status: 'not-loaded' };
  });

  it('offers exactly the catalog values', () => {
    expect(LANDING_SETTING_OPTIONS.map((o) => o.value)).toEqual([...PREFERENCE_CATALOG.landing_setting.values]);
  });

  it('shows a pick at once, before the lane snapshot catches up', () => {
    preferences.value = { status: 'loaded', data: { landing_setting: 'another-host' } };
    expect(shownSetting(currentLandingSetting(), 'here')).toBe('another-host');
  });

  it('ignores a stored value outside the catalog', () => {
    preferences.value = { status: 'loaded', data: { landing_setting: 'bogus' } };
    expect(currentLandingSetting()).toBeNull();
  });
});

describe('shownSetting', () => {
  it('shows the stored value, else the engine value, else nothing yet', () => {
    expect(shownSetting('another-host', 'here')).toBe('another-host');
    expect(shownSetting(null, 'here')).toBe('here');
    expect(shownSetting(null, undefined)).toBeNull();
  });
});
