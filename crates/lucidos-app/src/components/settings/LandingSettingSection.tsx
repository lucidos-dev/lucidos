import type { LandingSetting } from '../../api/client';
import { useDelayedFlag } from '../../hooks/useDelayedLoading';
import { currentLandingSetting, setLandingSetting } from '../../store/actions/preferences';
import { landingLane, preferences } from '../../store/store';
import { Dropdown, DropdownSkeleton, type DropdownOption } from '../shared/Dropdown';
import { LoadableError } from '../shared/LoadableError';
import { LoadingFade } from '../shared/LoadingFade';
import { shownSetting } from './shownSetting';

export const LANDING_SETTING_OPTIONS: DropdownOption[] = [
  { value: 'here', label: 'Here', description: 'This workspace lands changes on main' },
  { value: 'another-host', label: 'Another host', description: 'Send changes to the lander through origin' },
];

export function LandingSettingSection() {
  const prefs = preferences.value;
  const setting =
    prefs.status === 'loaded' ? shownSetting(currentLandingSetting(), landingLane.value.setting) : null;
  const showSkeleton = useDelayedFlag(setting === null && prefs.status !== 'failed');

  return (
    <div class="settings-section">
      <div class="settings-section-title" data-search-anchor="coding-agents:landing">
        Landing
      </div>
      {prefs.status === 'failed' && <LoadableError noun="preferences" error={prefs.error} />}
      <div class="list-rows">
        <div class="list-row">
          <div class="list-row-info">
            <div class="title">Land changes</div>
            <div class="list-row-details list-row-details-prose">
              Set one workspace per repository to Here. Changes from the other workspaces wait for that lander.
            </div>
          </div>
          <div class="list-row-actions">
            <LoadingFade class="dropdown-slot" showSkeleton={showSkeleton} skeleton={<DropdownSkeleton w="7rem" />}>
              {setting !== null ? (
                <Dropdown
                  options={LANDING_SETTING_OPTIONS}
                  value={setting}
                  onChange={(value) => void setLandingSetting(value as LandingSetting)}
                />
              ) : null}
            </LoadingFade>
          </div>
        </div>
      </div>
    </div>
  );
}
