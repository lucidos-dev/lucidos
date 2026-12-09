import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { Terminal, type ITerminalOptions } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import './terminal.css';
import {
  getTerminalStatus, isTerminalDisabled, killTerminal, mintTerminalTicket, openTerminal,
  type TerminalSize,
} from '../../api/client/terminal';
import { errorDetail } from '../../utils/errorDetail';
import { showConfirm, showToast, threadMap } from '../../store/store';
import { appearanceVersion, currentTerminalEnabled } from '../../store/actions/preferences';
import { openSettingsSubview } from '../../store/actions/menu';
import { takeTerminalOpenIntent, threadCanHaveTerminal } from '../../store/actions/terminal';
import { viewportIsMobile } from '../../utils/viewport';
import { onPageWake } from '../../utils/pageVisit';
import { copyToClipboard } from '../../utils/clipboard';
import { terminalSocketUrl } from '../../utils/socketUrl';
import { blockedRelayGateway, RelayBlockedError } from '../../utils/socketProbe';
import { RelayBlockedExplainer } from './RelayBlockedExplainer';
import { TerminalKeyRow, TerminalPasteBar } from './TerminalKeyRow';
import { TerminalConnection, type ConnectionState } from '../../terminal/connection';
import { terminalTheme } from '../../terminal/theme';
import { installHyperlinks, labelShowsTarget } from '../../terminal/hyperlinks';
import { openUrlOutsideApp } from '../../store/actions/artifacts';
import { CTRL_KEY_ID, PASTE_KEY_ID, withControl, type KeyRowKey } from '../../terminal/keyRow';
import { exitCauseText, terminalStatusText, type TerminalPhase } from '../../terminal/phase';
import { CopyIcon } from '../shared/icons';

const RESIZE_DEBOUNCE_MS = 100;

interface Live {
  terminalId: string;
  connection: TerminalConnection;
}

function visibleText(term: Terminal): string {
  if (term.hasSelection()) return term.getSelection();
  const buffer = term.buffer.active;
  const lines: string[] = [];
  for (let row = 0; row < term.rows; row++) {
    lines.push(buffer.getLine(buffer.viewportY + row)?.translateToString(true) ?? '');
  }
  return lines.join('\n').replace(/\s+$/, '');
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
  const attachedRef = useRef(false);
  const focusOnAttach = useRef(false);
  const ctrlRef = useRef(false);
  const [phase, setPhase] = useState<TerminalPhase>({ kind: 'checking' });
  const [attachments, setAttachments] = useState(0);
  const [ctrlArmed, setCtrlArmed] = useState(false);
  const [pasteOpen, setPasteOpen] = useState(false);

  const meta = threadMap.value.get(threadId)?.meta;
  const switchOn = currentTerminalEnabled();
  const canRespawn = switchOn && !!meta && threadCanHaveTerminal(meta);

  function armCtrl(armed: boolean): void {
    ctrlRef.current = armed;
    setCtrlArmed(armed);
  }

  function ownSize(): TerminalSize {
    const term = termRef.current;
    fitRef.current?.fit();
    return { cols: term?.cols ?? 80, rows: term?.rows ?? 24 };
  }

  function detach(): void {
    liveRef.current?.connection.dispose();
    liveRef.current = null;
  }

  function attach(terminalId: string, ticket: string | null, focus = false): void {
    detach();
    const term = termRef.current;
    if (!term) return;
    const connection = new TerminalConnection(
      {
        mintTicket: async () => (await mintTerminalTicket(threadId, terminalId)).ticket,
        socketUrl: (t) => terminalSocketUrl(threadId, terminalId, t),
        openSocket: (url) => new WebSocket(url),
        schedule: (run, ms) => {
          const timer = setTimeout(run, ms);
          return () => clearTimeout(timer);
        },
      },
      {
        write: (data) => term.write(data),
        reset: () => term.reset(),
        size: ({ cols, rows }) => { if (cols !== term.cols || rows !== term.rows) term.resize(cols, rows); },
        attachments: setAttachments,
        state: (state: ConnectionState) => setPhase(state.kind === 'disabled' ? { kind: 'off' } : { kind: 'live', state }),
      },
      ownSize(),
      ticket,
    );
    liveRef.current = { terminalId, connection };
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

  async function check(): Promise<void> {
    try {
      const status = await getTerminalStatus(threadId);
      if (!status.enabled) {
        setPhase({ kind: 'off' });
      } else if (status.terminal) {
        const gateway = await blockedRelayGateway();
        if (gateway) setPhase({ kind: 'relay-blocked', gateway });
        else attach(status.terminal.terminal_id, null);
      } else if (takeTerminalOpenIntent(threadId)) {
        await startShell();
      } else {
        setPhase({ kind: 'none' });
      }
    } catch (err) {
      setPhase({ kind: 'failed', message: errorDetail(err) });
    }
  }

  async function kill(): Promise<void> {
    const live = liveRef.current;
    if (!live) return;
    try {
      await killTerminal(threadId, live.terminalId);
    } catch (err) {
      showToast(`Could not end the shell: ${errorDetail(err)}`, 'error');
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
      pasteIntoTerminal(await clipboard.readText());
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
      textarea.setAttribute('autocapitalize', 'off');
      textarea.setAttribute('autocorrect', 'off');
      textarea.setAttribute('autocomplete', 'off');
      textarea.spellcheck = false;
    }
    termRef.current = term;
    fitRef.current = fit;
    fit.fit();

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
      fit.fit();
      const connection = liveRef.current?.connection;
      connection?.resize({ cols: term.cols, rows: term.rows });
      connection?.focus();
    };
    textarea?.addEventListener('focus', onFocus);

    let resizeTimer: ReturnType<typeof setTimeout> | undefined;
    const observer = new ResizeObserver(() => {
      clearTimeout(resizeTimer);
      resizeTimer = setTimeout(() => {
        fit.fit();
        liveRef.current?.connection.resize({ cols: term.cols, rows: term.rows });
      }, RESIZE_DEBOUNCE_MS);
    });
    observer.observe(host);
    const resume = () => {
      if (document.visibilityState === 'visible') liveRef.current?.connection.resumeNow();
    };
    const stopResume = onPageWake(resume);
    window.addEventListener('focus', resume);

    void check();

    return () => {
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
    fitRef.current?.fit();
    liveRef.current?.connection.resize({ cols: term.cols, rows: term.rows });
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
      term.focus();
    }
  }, [live]);

  const where = meta?.channel === 'claude_code' ? 'Worktree' : 'Workspace data';
  const status = terminalStatusText(shown, { where, attachments, mobile });
  const ended = shown.kind === 'live' && (shown.state.kind === 'ended' || shown.state.kind === 'gone');
  const offerNewShell = canRespawn && (shown.kind === 'none' || shown.kind === 'failed' || ended);

  return (
    <div class="content-view-full-bleed active terminal-view" data-phase={shown.kind === 'live' ? shown.state.kind : shown.kind}>
      <div class="terminal-status-line">
        <span class="terminal-status-text" data-role="terminal-status">
          {live && <span class="terminal-live-dot" aria-hidden="true" />}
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
        {(live || ended) && (
          <button type="button" class="icon-btn" aria-label="Copy" data-tooltip="Copy the selection or the screen"
            onClick={() => { const term = termRef.current; if (term) copyToClipboard(visibleText(term)); }}>
            <CopyIcon />
          </button>
        )}
        {live && <button type="button" class="action-btn action-btn-danger" onClick={() => void kill()}>Kill</button>}
        {shown.kind === 'relay-blocked' && (
          <button type="button" class="action-btn" onClick={() => { setPhase({ kind: 'checking' }); void check(); }}>
            Try again
          </button>
        )}
        {offerNewShell && (
          <button type="button" class="action-btn" onClick={() => void startShell()}>New shell</button>
        )}
      </div>
      <div class="terminal-screen" ref={hostRef} />
      {mobile && live && (
        pasteOpen
          ? <TerminalPasteBar canSend={attached} onPaste={pasteIntoTerminal} onCancel={closePasteBar} />
          : <TerminalKeyRow ctrlArmed={ctrlArmed} onPress={pressKey} />
      )}
    </div>
  );
}
