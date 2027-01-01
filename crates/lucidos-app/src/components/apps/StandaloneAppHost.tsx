import { useEffect } from 'preact/hooks';
import { AppFrame } from './AppFrame';
import { dismissBootSplash } from '../../utils/bootSplash';
import { installRestoreRuntime } from '../../store/restoreRuntime';
import { installAppBridge } from '../../store/actions/app-bridge';
import { installAppFrameMessages } from '../../store/actions/app-frame-messages';
import { installAppKeybindingsSync } from '../../store/actions/app-keybindings';
import { installAppExternalLinksSync } from '../../store/actions/app-external-links';
import { loadPreferences } from '../../store/actions/preferences';
import {
  connectThreadEvents,
  disconnectThreadEvents,
} from '../../store/actions/thread-stream';
import {
  startFrameCapabilityRenewal,
  stopFrameCapabilityRenewal,
} from '../../store/actions/frame-capability';

export interface StandaloneAppHostProps {
  appId: string;
}

export function StandaloneAppHost({ appId }: StandaloneAppHostProps) {
  useEffect(() => {
    document.title = appId;
    installRestoreRuntime();
    const stops = [
      installAppBridge(),
      installAppFrameMessages(),
      installAppKeybindingsSync(),
      installAppExternalLinksSync(),
    ];
    startFrameCapabilityRenewal();
    connectThreadEvents();
    void loadPreferences();
    dismissBootSplash();
    return () => {
      disconnectThreadEvents();
      stopFrameCapabilityRenewal();
      for (const stop of stops) stop();
    };
  }, [appId]);

  const frameSrc = `${window.location.pathname}${window.location.search}${window.location.hash}`;

  return (
    <div class="standalone-app-host" data-role="standalone-app-host" data-app-id={appId}>
      <AppFrame
        src={frameSrc}
        reveal="on-load"
        label={{ app: appId, place: 'standalone' }}
      />
    </div>
  );
}
