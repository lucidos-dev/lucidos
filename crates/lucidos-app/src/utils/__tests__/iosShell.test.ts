// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import names from '../../../../../ios/bridge-fixtures/names.json';
import fromPage from '../../../../../ios/bridge-fixtures/from-page.json';
import fromShell from '../../../../../ios/bridge-fixtures/from-shell.json';
import {
  IOS_SHELL_EVENT,
  IOS_SHELL_HANDLER,
  IOS_SHELL_PROTOCOL,
  announceCallEnded,
  announceChangeServerControl,
  announcePageReady,
  askIosShell,
  claimIosKeyboard,
  decodeShellMessage,
  decodeShellReply,
  encodePageMessage,
  inIosShell,
  onIosShellMessage,
  requestChangeServer,
  resetIosShellForTest,
  takeIosShellPairingSecret,
  type PageMessage,
  type ShellMessage,
  type ShellReply,
} from '../iosShell';
import { installFakeIosShell, type FakeIosShell } from './fakeIosShell';

const SECRET = 'ldp_abcdefghijklmnopqrstuvwxyz';

let shell: FakeIosShell | null = null;

beforeEach(() => resetIosShellForTest());

afterEach(() => {
  shell?.remove();
  shell = null;
  vi.restoreAllMocks();
});

const PAGE_MESSAGES: Record<string, PageMessage> = {
  'page-ready': { type: 'page-ready' },
  'pairing-secret-requested': { type: 'pairing-secret-requested' },
  'keyboard-owned': { type: 'keyboard-owned' },
  'change-server-shown': { type: 'change-server-shown', shown: true },
  'change-server-hidden': { type: 'change-server-shown', shown: false },
  'change-server-requested': { type: 'change-server-requested' },
  'call-started': { type: 'call-started' },
  'call-ended': { type: 'call-ended' },
};

const REPLIES: Record<string, ShellReply> = {
  'shell-ready': { type: 'shell-ready', server: 'mymac.example.ts.net' },
  'pairing-secret': { type: 'pairing-secret', secret: SECRET },
  'no-pairing-secret': { type: 'pairing-secret', secret: null },
  accepted: { type: 'accepted' },
  refused: { type: 'refused' },
  'unknown-message': { type: 'unknown-message' },
};

const SHELL_MESSAGES: Record<string, ShellMessage> = {
  'keyboard-changed': { type: 'keyboard-changed', height: 336, durationMs: 250 },
  'call-interrupted': { type: 'call-interrupted' },
  unknown: { type: 'unknown' },
};

describe('the contract in ios/bridge-fixtures', () => {
  it('uses the same names and protocol as the shell', () => {
    expect({ handler: IOS_SHELL_HANDLER, event: IOS_SHELL_EVENT, protocol: IOS_SHELL_PROTOCOL }).toEqual(names);
  });

  const current = fromPage.filter((fixture) => !('same_as' in fixture));

  it('has a page message for every fixture, and no other', () => {
    expect(current.map((fixture) => fixture.name).sort()).toEqual(Object.keys(PAGE_MESSAGES).sort());
  });

  it.each(current)('encodes $name', ({ name, message }) => {
    expect(encodePageMessage(PAGE_MESSAGES[name])).toEqual(message);
  });

  it('has a reply and a message for every fixture, and no other', () => {
    expect(fromShell.replies.map((fixture) => fixture.name).sort()).toEqual(Object.keys(REPLIES).sort());
    expect([...fromShell.messages.map((fixture) => fixture.name), 'unknown'].sort())
      .toEqual(Object.keys(SHELL_MESSAGES).sort());
  });

  it.each(fromShell.replies)('decodes the reply $name', ({ name, message }) => {
    expect(decodeShellReply(message)).toEqual(REPLIES[name]);
  });

  it.each(fromShell.messages)('decodes the message $name', ({ name, message }) => {
    expect(decodeShellMessage(message)).toEqual(SHELL_MESSAGES[name]);
  });

  it.each(fromShell.from_a_newer_shell)('reads $name as $same_as', ({ message, same_as }) => {
    expect(decodeShellMessage(message)).toEqual(SHELL_MESSAGES[same_as]);
  });

  it.each([
    [null],
    [undefined],
    ['keyboard-changed'],
    [{}],
    [{ type: 7 }],
    [{ type: 'keyboard-changed' }],
    [{ type: 'keyboard-changed', height: '336', duration_ms: 250 }],
    [{ type: 'keyboard-changed', height: Number.NaN, duration_ms: 250 }],
    [{ type: 'keyboard-changed', height: -1, duration_ms: 250 }],
  ])('ignores the message %o', (message) => {
    expect(decodeShellMessage(message)).toEqual({ type: 'unknown' });
  });

  it.each([[null], [undefined], [{}], [{ type: 'pairing-secret' }], [{ type: 'from-a-newer-shell' }]])(
    'ignores the reply %o',
    (reply) => {
      expect(decodeShellReply(reply)).toEqual({ type: 'unknown' });
    },
  );
});

describe('a page outside the shell', () => {
  it('listens for nothing and gets no answer', async () => {
    const listen = vi.spyOn(window, 'addEventListener');
    expect(inIosShell()).toBe(false);
    announcePageReady();
    announceChangeServerControl()();
    claimIosKeyboard();
    announceCallEnded();
    onIosShellMessage(() => {})();
    expect(await takeIosShellPairingSecret()).toBeNull();
    expect(await askIosShell({ type: 'call-started' })).toEqual({ type: 'unknown' });
    expect(listen).not.toHaveBeenCalled();
  });

  it('is not the shell in a WebKit view with other handlers', () => {
    const host = window as unknown as { webkit?: unknown };
    host.webkit = { messageHandlers: { ipc: { postMessage: vi.fn() } } };
    expect(inIosShell()).toBe(false);
    delete host.webkit;
  });
});

describe('a page inside the shell', () => {
  it('says it is ready', () => {
    shell = installFakeIosShell();
    announcePageReady();
    expect(shell.posted).toEqual([{ type: 'page-ready', protocol: names.protocol }]);
  });

  it('says when it draws Change server, and when it stops', () => {
    shell = installFakeIosShell();
    const stop = announceChangeServerControl();
    expect(shell.posted).toEqual([{ type: 'change-server-shown', shown: true }]);
    stop();
    expect(shell.posted[1]).toEqual({ type: 'change-server-shown', shown: false });
  });

  it('repeats what still stands when the page comes back from the page cache', () => {
    shell = installFakeIosShell();
    announcePageReady();
    claimIosKeyboard();
    const stop = announceChangeServerControl();
    announceCallEnded();
    stop();
    shell.posted.length = 0;
    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: false }));
    expect(shell.posted).toEqual([]);
    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    expect(shell.posted).toEqual([
      { type: 'page-ready', protocol: names.protocol },
      { type: 'keyboard-owned' },
      { type: 'change-server-shown', shown: false },
    ]);
  });

  it('delivers known messages until the listener stops', () => {
    shell = installFakeIosShell();
    const heard: ShellMessage[] = [];
    const stop = onIosShellMessage((message) => heard.push(message));
    shell.send({ type: 'from-a-newer-shell', value: 7 });
    shell.send({ type: 'call-interrupted' });
    stop();
    shell.send({ type: 'call-interrupted' });
    expect(heard).toEqual([{ type: 'call-interrupted' }]);
  });

  it('asks for the pairing secret once', async () => {
    shell = installFakeIosShell(() => ({ type: 'pairing-secret', secret: SECRET }));
    expect(await takeIosShellPairingSecret()).toBe(SECRET);
    expect(await takeIosShellPairingSecret()).toBeNull();
    expect(shell.posted).toEqual([{ type: 'pairing-secret-requested' }]);
  });

  it.each([
    ['refuses', () => ({ type: 'refused' })],
    ['is older', () => ({ type: 'unknown-message' })],
    ['holds none', () => ({ type: 'pairing-secret', secret: null })],
    ['sends something else', () => ({ type: 'pairing-secret', secret: '12345678' })],
    ['fails', () => { throw new Error('gone'); }],
  ])('has no pairing secret when the shell %s', async (_case, answer) => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    shell = installFakeIosShell(answer);
    expect(await takeIosShellPairingSecret()).toBeNull();
  });

  it('reports whether the shell took a Change server request', async () => {
    shell = installFakeIosShell();
    expect(await requestChangeServer()).toBe(true);
    expect(shell.posted).toEqual([{ type: 'change-server-requested' }]);
    shell.remove();
    shell = installFakeIosShell(() => ({ type: 'refused' }));
    expect(await requestChangeServer()).toBe(false);
  });
});
