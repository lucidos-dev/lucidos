import { showToast } from '../../store/store';
import { errorDetail } from '../../utils/errorDetail';
import { inIosShell, requestChangeServer } from '../../utils/iosShell';

function sayItFailed(message: string): void {
  showToast(message, 'error', { showWhileUnavailable: true });
}

async function changeServer(): Promise<void> {
  try {
    if (await requestChangeServer()) return;
    sayItFailed('The Lucidos app did not open its connect screen. Close the app, open it and try again.');
  } catch (err) {
    sayItFailed(`Could not change server: ${errorDetail(err)}`);
  }
}

export function ChangeServerRow() {
  if (!inIosShell()) return null;
  return (
    <div class="settings-section this-app-card" data-search-anchor="access:this-app">
      <div class="this-app-server">
        <strong>This app</strong>
        <span class="this-app-host">{location.host}</span>
      </div>
      <button class="action-btn action-btn-secondary" type="button" onClick={() => void changeServer()}>
        Change server
      </button>
    </div>
  );
}
