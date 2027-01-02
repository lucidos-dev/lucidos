import { useEffect, useState } from 'preact/hooks';
import { NOTIFY_WHEN_NEEDED_ID, setUpNotifyWhenNeeded } from '../../store/actions/notify-when-needed-offer';
import { loadInstalledPlugins } from '../../store/actions/plugins';
import { installedPlugins } from '../../store/store';

export function NotifyWhenNeededRow() {
  const plugins = installedPlugins.value;
  const installed = plugins.status === 'loaded' && plugins.data.some((plugin) => plugin.id === NOTIFY_WHEN_NEEDED_ID);
  const checking = plugins.status === 'not-loaded' || plugins.status === 'loading';
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (installedPlugins.peek().status !== 'loaded') void loadInstalledPlugins();
  }, []);

  async function setUp() {
    setBusy(true);
    try {
      await setUpNotifyWhenNeeded();
    } finally {
      setBusy(false);
    }
  }

  return (
    <div class="settings-row">
      <span class="settings-row-label">Notify me when an agent needs me</span>
      {installed ? <span>Installed</span> : (
        <button class="action-btn" type="button" disabled={busy || checking} onClick={() => void setUp()}>Set up</button>
      )}
    </div>
  );
}
