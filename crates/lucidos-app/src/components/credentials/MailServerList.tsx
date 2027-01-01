import { useEffect, useState } from 'preact/hooks';
import { getEmailAccount } from '../../api/client';
import { useDelayedLoading } from '../../hooks/useDelayedLoading';
import { toFailed, type Loadable, type MailDestination } from '../../store/types';
import { LoadableError } from '../shared/LoadableError';
import { LoadingFade } from '../shared/LoadingFade';
import { SkeletonProvider, SkText } from '../shared/Skeleton';

export function useMailServers(account: string | null): {
  servers: Loadable<MailDestination>;
  reread: () => void;
} {
  const [servers, setServers] = useState<Loadable<MailDestination>>({ status: 'loading' });
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (account === null) return;
    let cancelled = false;
    getEmailAccount(account)
      .then(({ imap_host, imap_port, smtp_host, smtp_port, username, use_tls }) => {
        if (cancelled) return;
        setServers({
          status: 'loaded',
          data: { imap_host, imap_port, smtp_host, smtp_port, username, use_tls },
        });
      })
      .catch((error) => {
        if (!cancelled) setServers(toFailed(error));
      });
    return () => {
      cancelled = true;
    };
  }, [account, attempt]);

  function reread() {
    setServers((shown) => (shown.status === 'loaded' ? shown : { status: 'loading' }));
    setAttempt((n) => n + 1);
  }

  return { servers, reread };
}

const ROWS: [string, (to: MailDestination) => string][] = [
  ['Incoming', (to) => `${to.imap_host}, port ${to.imap_port}`],
  ['Outgoing', (to) => `${to.smtp_host}, port ${to.smtp_port}`],
  ['Username', (to) => to.username],
  ['Encryption', (to) => (to.use_tls ? 'On' : 'Off. The password can be read on the way.')],
];

function ServerRows({ to }: { to: MailDestination | null }) {
  return (
    <div class="email-confirm-meta">
      {ROWS.map(([label, value]) => (
        <div class="email-confirm-meta-row" key={label}>
          <span class="email-confirm-meta-label">{label}</span>
          <span class="email-confirm-meta-value">{to ? value(to) : <SkText w="12rem" />}</span>
        </div>
      ))}
    </div>
  );
}

export function MailServerList({
  servers,
  onRetry,
}: {
  servers: Loadable<MailDestination>;
  onRetry: () => void;
}) {
  const showSkeleton = useDelayedLoading(servers);
  return (
    <div class="form-group mail-server-list">
      <label>This password will be sent to</label>
      {servers.status === 'failed' ? (
        <LoadableError error={servers.error} noun="mail servers" onRetry={onRetry} />
      ) : (
        <LoadingFade
          showSkeleton={showSkeleton}
          skeleton={
            <SkeletonProvider>
              <ServerRows to={null} />
            </SkeletonProvider>
          }
        >
          {servers.status === 'loaded' && <ServerRows to={servers.data} />}
        </LoadingFade>
      )}
    </div>
  );
}
