import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { Terminal, type ITerminalOptions } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import './terminal.css';
import {
  getTerminalStatus, isTerminalDisabled, mintTerminalTicket, openTerminal,
  type TerminalSize,
} from '../../api/client/terminal';
import { errorDetail } from '../../utils/errorDetail';
import { isTextInput } from '../../utils/dom';
import { focusedPane, showConfirm, showToast, threadMap } from '../../store/store';
import { appearanceVersion, currentTerminalEnabled } from '../../store/actions/preferences';
import { openSettingsSubview } from '../../store/actions/menu';
import { takeTerminalOpenIntent, threadCanHaveTerminal } from '../../store/actions/terminal';
import { viewportIsMobile } from '../../utils/viewport';
import { onPageWake } from '../../utils/pageVisit';
import { terminalSocketUrl } from '../../utils/socketUrl';
import { blockedRelayGateway, RelayBlockedError } from '../../utils/socketProbe';
import { RelayBlockedExplainer } from './RelayBlockedExplainer';
import { TerminalKeyRow, TerminalPasteBar } from './TerminalKeyRow';
import { TerminalConnection, type ConnectionState } from '../../terminal/connection';
import { terminalTheme } from '../../terminal/theme';
import { installHyperlinks, labelShowsTarget } from '../../terminal/hyperlinks';
import { openUrlOutsideApp } from '../../store/actions/artifacts';
import { CTRL_KEY_ID, PASTE_KEY_ID, withControl, type KeyRowKey } from '../../terminal/keyRow';
import { exitCauseText, inputRefusalText, terminalStatusText, type TerminalPhase } from '../../terminal/phase';
import { hostCanFit, waitForPaneSettle } from '../../terminal/layout';
import { closeWithRun, inRun, onRunEnd, runTimeout } from '../../store/workspaceRun';

const RESIZE_DEBOUNCE_MS = 100;

interface Live {
  terminalId: string;
  connection: TerminalConnection;
  stopOnEnd(): void;
}

function appearanceOptions(host: HTMLElement): Pick<ITerminalOptions, 'fontFamily' | 'fontSize' | 'theme'> {
  const style = getComputedStyle(host);
  return {
    fontFamily: style.getPropertyValue('--font-mono').trim() || 'monospace',
    fontSize: parseFloat(style.fontSize) || 13,
    theme: terminalTheme(),
  };
}

const LINK_SOURCE = 'the terminal';

async function openTerminalLink(uri: string, label: string): Promise<void> {
  if (!labelShowsTarget(label, uri)) {
    const message = `This terminal link shows "${label.trim()}" but goes to:\n\n${uri}`;
    if (!(await showConfirm(message, 'Open link', { variant: 'default' }))) return;
  }
  openUrlOutsideApp(uri, LINK_SOURCE);
}

function failurePhase(err: unknown): TerminalPhase {
  if (isTerminalDisabled(err)) return { kind: 'off' };
  if (err instanceof RelayBlockedError) return { kind: 'relay-blocked', gateway: err.gateway };
  return { kind: 'failed', message: errorDetail(err) };
}

export function TerminalView({ threadId, layout }: { threadId: string; layout: 'desktop' | 'mobile' }) {
  const activeLayout = layout === (viewportIsMobile.value ? 'mobile' : 'desktop');
  if (!activeLayout) return null;
  return <TerminalSurface key={threadId} threadId={threadId} mobile={layout === 'mobile'} />;
}

function TerminalSurface({ threadId, mobile }: { threadId: string; mobile: boolean }) {
  const hostRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const liveRef = useRef<Live | null>(null);
  const checkAbortRef = useRef<AbortController | null>(null);
  const attachedRef = useRef(false);
  const focusOnAttach = useRef(false);
  const ctrlRef = useRef(false);
  const [phase, setPhase] = useState<TerminalPhase>({ kind: 'checking' });
  const [ctrlArmed, setCtrlArmed] = useState(false);
  const [pasteOpen, setPasteOpen] = useState(false);

  const meta = threadMap.value.get(threadId)?.meta;
  const switchOn = currentTerminalEnabled();
  const canRespawn = switchOn && !!meta && threadCanHaveTerminal(meta);

  function armCtrl(armed: boolean): void {
    ctrlRef.current = armed;
    setCtrlArmed(armed);
  }

  function fitToHost(): boolean {
    const host = hostRef.current;
    const term = termRef.current;
    const fit = fitRef.current;
    if (!host || !term || !fit || !hostCanFit(host)) return false;
    const prevCols = term.cols;
    fit.fit();
    if (term.cols !== prevCols) term.clearSelection();
    return true;
  }

  function ownSize(): TerminalSize {
    const term = termRef.current;
    fitToHost();
    return { cols: term?.cols ?? 80, rows: term?.rows ?? 24 };
  }

  function detach(): void {
    liveRef.current?.stopOnEnd();
    liveRef.current?.connection.dispose();
    liveRef.current = null;
  }

  function attach(terminalId: string, ticket: string | null, focus = false): void {
    detach();
    const term = termRef.current;
    if (!term) return;
    term.clearSelection();
    const connection = new TerminalConnection(
      {
        mintTicket: async () => (await mintTerminalTicket(threadId, terminalId)).ticket,
        socketUrl: (t) => terminalSocketUrl(threadId, terminalId, t),
        openSocket: (url) => closeWithRun(new WebSocket(url)),
        schedule: (run, ms) => {
          const timer = runTimeout(run, ms);
          return () => clearTimeout(timer);
        },
      },
      {
        write: (data) => term.write(data),
        reset: () => { term.clearSelection(); term.reset(); },
        size: ({ cols, rows }) => {
          if (cols === term.cols && rows === term.rows) return;
          const colsChanged = cols !== term.cols;
          term.resize(cols, rows);
          if (colsChanged) term.clearSelection();
        },
        attachments: () => {},
        inputRefused: (reason) => showToast(inputRefusalText(reason), 'error'),
        state: (state: ConnectionState) => {
          if (state.kind === 'attached') term.clearSelection();
          if (state.kind === 'ended' || state.kind === 'gone') term.reset();
          setPhase(state.kind === 'disabled' ? { kind: 'off' } : { kind: 'live', state });
        },
      },
      ownSize(),
      ticket,
    );
    liveRef.current = { terminalId, connection, stopOnEnd: onRunEnd(detach) };
    focusOnAttach.current = focus;
    connection.start();
  }

  async function startShell(): Promise<void> {
    armCtrl(false);
    setPasteOpen(false);
    setPhase({ kind: 'checking' });
    try {
      const opened = await openTerminal(threadId, ownSize());
      termRef.current?.reset();
      attach(opened.terminal_id, opened.ticket, true);
    } catch (err) {
      setPhase(failurePhase(err));
    }
  }

  function runCheck(): void {
    checkAbortRef.current?.abort();
    const abort = new AbortController();
    checkAbortRef.current = abort;
    void check(abort.signal);
  }

  async function check(signal?: AbortSignal): Promise<void> {
    const host = hostRef.current;
    try {
      const [status] = await Promise.all([
        getTerminalStatus(threadId),
        host && signal ? waitForPaneSettle(host, signal) : Promise.resolve(),
      ]);
      if (signal?.aborted) return;
      const openedByUser = takeTerminalOpenIntent(threadId);
      if (!status.enabled) {
        setPhase({ kind: 'off' });
      } else if (status.terminal) {
        const gateway = await blockedRelayGateway();
        if (signal?.aborted) return;
        if (gateway) setPhase({ kind: 'relay-blocked', gateway });
        else attach(status.terminal.terminal_id, null, openedByUser || (!mobile && focusedPane.value === 'content'));
      } else if (openedByUser) {
        await startShell();
      } else {
        setPhase({ kind: 'none' });
      }
    } catch (err) {
      if (signal?.aborted) return;
      setPhase({ kind: 'failed', message: errorDetail(err) });
    }
  }

  function pasteIntoTerminal(text: string): void {
    if (!attachedRef.current) return;
    armCtrl(false);
    setPasteOpen(false);
    if (text) termRef.current?.paste(text);
    termRef.current?.focus();
  }

  function closePasteBar(): void {
    setPasteOpen(false);
    termRef.current?.focus();
  }

  async function paste(): Promise<void> {
    const clipboard = navigator.clipboard;
    if (typeof clipboard?.readText !== 'function') {
      setPasteOpen(true);
      return;
    }
    try {
      pasteIntoTerminal(await inRun(clipboard.readText()));
    } catch {
      setPasteOpen(true);
    }
  }

  function pressKey(key: KeyRowKey): void {
    if (key.id === CTRL_KEY_ID) {
      armCtrl(!ctrlRef.current);
      return;
    }
    if (key.id === PASTE_KEY_ID) {
      void paste();
      return;
    }
    if (key.bytes) liveRef.current?.connection.input(key.bytes);
    armCtrl(false);
  }

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const term = new Terminal({
      cursorBlink: false,
      cursorInactiveStyle: 'none',
      scrollback: 5000,
      ...appearanceOptions(host),
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    const hyperlinks = installHyperlinks(term, openTerminalLink);
    term.open(host);
    const textarea = term.textarea;
    if (textarea) {
      textarea.disabled = true;
      textarea.setAttribute('data-escape-self', '');
      textarea.setAttribute('autocapitalize', 'off');
      textarea.setAttribute('autocorrect', 'off');
      textarea.setAttribute('autocomplete', 'off');
      textarea.spellcheck = false;
    }
    termRef.current = term;
    fitRef.current = fit;
    fitToHost();

    const send = (data: string) => {
      const typed = ctrlRef.current ? withControl(data) : data;
      if (ctrlRef.current) armCtrl(false);
      liveRef.current?.connection.input(typed);
    };
    const onData = term.onData(send);
    const onBinary = term.onBinary((data) => {
      liveRef.current?.connection.input(Uint8Array.from(data, (c) => c.charCodeAt(0)));
    });
    const onFocus = () => {
      if (fitToHost()) {
        liveRef.current?.connection.resize({ cols: term.cols, rows: term.rows });
      }
      liveRef.current?.connection.focus();
    };
    textarea?.addEventListener('focus', onFocus);

    let fitFrame = 0;
    let resizeTimer: ReturnType<typeof setTimeout> | undefined;
    const observer = new ResizeObserver(() => {
      if (!hostCanFit(host)) return;
      if (!fitFrame) {
        fitFrame = requestAnimationFrame(() => {
          fitFrame = 0;
          fitToHost();
        });
      }
      clearTimeout(resizeTimer);
      resizeTimer = runTimeout(() => {
        if (!fitToHost()) return;
        liveRef.current?.connection.resize({ cols: term.cols, rows: term.rows });
      }, RESIZE_DEBOUNCE_MS);
    });
    observer.observe(host);
    const resume = () => {
      if (document.visibilityState === 'visible') liveRef.current?.connection.resumeNow();
    };
    const stopResume = onPageWake(resume);
    window.addEventListener('focus', resume);

    runCheck();

    return () => {
      checkAbortRef.current?.abort();
      checkAbortRef.current = null;
      if (fitFrame) cancelAnimationFrame(fitFrame);
      clearTimeout(resizeTimer);
      observer.disconnect();
      stopResume();
      window.removeEventListener('focus', resume);
      textarea?.removeEventListener('focus', onFocus);
      onData.dispose();
      onBinary.dispose();
      hyperlinks.dispose();
      detach();
      term.dispose();
      termRef.current = null;
      fitRef.current = null;
    };
  }, []);

  useEffect(() => {
    const term = termRef.current;
    const host = hostRef.current;
    if (!term || !host) return;
    const { fontFamily, fontSize, theme } = appearanceOptions(host);
    term.options.theme = theme;
    if (fontFamily === term.options.fontFamily && fontSize === term.options.fontSize) return;
    term.options.fontFamily = fontFamily;
    term.options.fontSize = fontSize;
    if (fitToHost()) {
      liveRef.current?.connection.resize({ cols: term.cols, rows: term.rows });
    }
  }, [appearanceVersion.value]);

  const shown: TerminalPhase = switchOn ? phase : { kind: 'off' };
  const live = shown.kind === 'live' && (shown.state.kind === 'attached' || shown.state.kind === 'reconnecting');
  const attached = shown.kind === 'live' && shown.state.kind === 'attached';
  attachedRef.current = attached;
  useLayoutEffect(() => {
    const term = termRef.current;
    const textarea = term?.textarea;
    if (!term || !textarea) return;
    term.options.cursorBlink = live;
    term.options.cursorInactiveStyle = live ? 'outline' : 'none';
    if (!live) {
      textarea.blur();
      setPasteOpen(false);
    }
    textarea.disabled = !live;
    if (live && focusOnAttach.current) {
      focusOnAttach.current = false;
      const canFocus = mobile ? !isTextInput(document.activeElement) : focusedPane.value === 'content';
      if (canFocus) term.focus();
    }
  }, [live]);

  const status = terminalStatusText(shown);
  const ended = shown.kind === 'live' && (shown.state.kind === 'ended' || shown.state.kind === 'gone');
  const offerNewShell = canRespawn && (shown.kind === 'none' || shown.kind === 'failed' || ended);

  return (
    <div class="content-view-full-bleed active terminal-view" data-phase={shown.kind === 'live' ? shown.state.kind : shown.kind}>
      {status && (
        <div key="status" class="terminal-status-line">
          <span class="terminal-status-text" data-role="terminal-status">
            {status}
            {shown.kind === 'live' && shown.state.kind === 'ended' && (
              <span class="terminal-exit-cause"> {exitCauseText(shown.state.cause, shown.state.status)}</span>
            )}
          </span>
          {shown.kind === 'relay-blocked' && <RelayBlockedExplainer gateway={shown.gateway} />}
          {shown.kind === 'off' && (
            <button type="button" class="accent-link" onClick={() => openSettingsSubview('developer')}>
              Open Settings
            </button>
          )}
          {shown.kind === 'relay-blocked' && (
            <button type="button" class="action-btn" onClick={() => { setPhase({ kind: 'checking' }); runCheck(); }}>
              Try again
            </button>
          )}
          {offerNewShell && (
            <button type="button" class="action-btn" onClick={() => void startShell()}>New shell</button>
          )}
        </div>
      )}
      <div
        key="screen"
        class="terminal-screen"
        onPointerDown={(e) => {
          if (e.target === e.currentTarget && live) {
            e.preventDefault();
            termRef.current?.focus();
          }
        }}
      >
        <div class="terminal-host" ref={hostRef} />
      </div>
      {mobile && live && (
        pasteOpen
          ? <TerminalPasteBar canSend={attached} onPaste={pasteIntoTerminal} onCancel={closePasteBar} />
          : <TerminalKeyRow ctrlArmed={ctrlArmed} onPress={pressKey} />
      )}
    </div>
  );
}
