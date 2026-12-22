import { useEffect, useState } from 'preact/hooks';
import { getBuildWatchLog, getEngineBuildLog } from '../../api/client';
import { openBuildLog, engineBuildLogVersion, type BuildLogSource } from '../../store/engineBuildLog';
import type { Loadable } from '../../store/types';
import { loadingIfFresh, toFailed } from '../../store/types';
import { useDelayedLoading } from '../../hooks/useDelayedLoading';
import { usePaneCentre } from '../../hooks/usePaneCentre';
import { useVersionedRefresh } from '../../hooks/useVersionedRefresh';
import { Overlay } from '../shared/Overlay';
import { SurfaceHead } from '../shared/Surface';
import { LoadingFade } from '../shared/LoadingFade';
import { LoadableError } from '../shared/LoadableError';
import { SkeletonProvider, SkText } from '../shared/Skeleton';

const BUILD_LOGS: Record<BuildLogSource, { title: string; read: (signal?: AbortSignal) => Promise<string> }> = {
  engine: { title: 'Build log', read: getEngineBuildLog },
  'build-watch': { title: 'Build-watch log', read: getBuildWatchLog },
};

export function BuildLogModal({ source }: { source: BuildLogSource }) {
  const log = BUILD_LOGS[source];
  const [output, setOutput] = useState<Loadable<string>>({ status: 'loading' });
  const [attempt, setAttempt] = useState(0);
  const showLoading = useDelayedLoading(output);
  const paneCentre = usePaneCentre('conversation');
  useVersionedRefresh(engineBuildLogVersion.value, false, () => setAttempt(value => value + 1));
  useEffect(() => {
    const controller = new AbortController();
    setOutput(loadingIfFresh);
    log.read(controller.signal)
      .then(data => { if (!controller.signal.aborted) setOutput({ status: 'loaded', data }); })
      .catch(error => { if (!controller.signal.aborted) setOutput(toFailed(error)); });
    return () => controller.abort();
  }, [attempt, log]);
  const close = () => { openBuildLog.value = null; };
  return (
    <Overlay open onClose={close} overlayClass="step-detail-overlay"
      panelClass="surface surface-raised surface-pane-centred step-detail-modal"
      panelStyle={paneCentre} panelRole="dialog" ariaModal dataRole="build-log">
      <SurfaceHead title={log.title} onClose={close} closeLabel={`Close ${log.title.toLowerCase()}`} />
      <div class="surface-body step-detail-body" tabIndex={-1}>
        {output.status === 'failed'
          ? <LoadableError error={output.error} noun="build output" onRetry={() => setAttempt(value => value + 1)} />
          : <LoadingFade showSkeleton={showLoading} skeleton={<SkeletonProvider><pre class="step-detail-full"><SkText w="80%" /></pre></SkeletonProvider>}>
            {output.status === 'loaded' && <pre class="step-detail-full">{output.data || 'No build output captured yet.'}</pre>}
          </LoadingFade>}
      </div>
    </Overlay>
  );
}
