
import type { BootAction } from './bootSplash';

export const STARTUP_STATUS_POLL_MS = 1_000;

export type StartupCommand = 'startup_status' | 'trust_loopback_ca' | 'startup_diagnostics';

interface StartupReport {
  label: string;
  trustButton: string | null;
  diagnosticButton: string | null;
}

export interface StartupStatusDeps {
  invoke: (cmd: StartupCommand) => Promise<unknown>;
  setStatus: (text: string) => void;
  setAction: (action: BootAction | null) => void;
  setInterval: (fn: () => void, ms: number) => number;
}

function parseReport(answer: unknown): StartupReport | null {
  if (typeof answer !== 'object' || answer === null) return null;
  const { label, trustButton, diagnosticButton } = answer as Record<string, unknown>;
  if (typeof label !== 'string' || label.length === 0) return null;
  return {
    label,
    trustButton: typeof trustButton === 'string' ? trustButton : null,
    diagnosticButton: typeof diagnosticButton === 'string' ? diagnosticButton : null,
  };
}

export function startStartupStatusPolling(deps: StartupStatusDeps): number {
  let diagnosticBusy = false;
  let diagnosticFailed = false;
  const pressTrust = () => {
    deps.setAction(null);
    void deps.invoke('trust_loopback_ca').then(tick, tick);
  };
  const pressDiagnostic = () => {
    if (diagnosticBusy) return;
    diagnosticBusy = true;
    diagnosticFailed = false;
    deps.setAction(null);
    void deps.invoke('startup_diagnostics').then(
      () => { diagnosticBusy = false; tick(); },
      () => { diagnosticBusy = false; diagnosticFailed = true; tick(); },
    );
  };
  function tick() {
    void deps
      .invoke('startup_status')
      .then((answer) => {
        const report = parseReport(answer);
        if (!report) return;
        deps.setStatus(report.label + (report.diagnosticButton && diagnosticFailed ? '\nCould not open the diagnostic reporter.' : ''));
        deps.setAction(report.trustButton ? { label: report.trustButton, onPress: pressTrust }
          : report.diagnosticButton && !diagnosticBusy ? { label: report.diagnosticButton, onPress: pressDiagnostic } : null);
      })
      .catch(() => {});
  }
  tick();
  return deps.setInterval(tick, STARTUP_STATUS_POLL_MS);
}
