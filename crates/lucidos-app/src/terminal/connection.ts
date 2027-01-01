import { TERMINAL_INPUT_FRAME_BYTES, TERMINAL_INPUT_QUEUE_BYTES } from '@lucidos/engine-constants';
import { ApiError } from '../api/client/_core';
import { isTerminalDisabled, type TerminalSize } from '../api/client/terminal';
import type { TerminalExitCause } from '../generated/thread-event-wire';
import { encodeClientFrame, parseServerFrame, type ClientFrame, type InputRefusal } from './frames';

export type ConnectionState =
  | { kind: 'connecting' }
  | { kind: 'attached' }
  | { kind: 'reconnecting'; attempt: number }
  | { kind: 'ended'; cause: TerminalExitCause; status: number | null }
  | { kind: 'gone' }
  | { kind: 'disabled' };

export interface TerminalSink {
  write(data: Uint8Array): void;
  reset(): void;
  size(size: TerminalSize): void;
  attachments(count: number): void;
  inputRefused(reason: InputRefusal): void;
  state(state: ConnectionState): void;
}

export interface SocketLike {
  binaryType: BinaryType;
  readonly readyState: number;
  onopen: ((ev: Event) => void) | null;
  onmessage: ((ev: MessageEvent) => void) | null;
  onclose: ((ev: CloseEvent) => void) | null;
  send(data: string | ArrayBufferLike | ArrayBufferView): void;
  close(): void;
}

export interface ConnectionDeps {
  mintTicket(): Promise<string>;
  socketUrl(ticket: string): string;
  openSocket(url: string): SocketLike;
  schedule(run: () => void, ms: number): () => void;
}

const OPEN = 1;
const WAKE_PROBE_MS = 3000;
const inputEncoder = new TextEncoder();
export const BACKOFF_MS = [250, 500, 1000, 2000, 4000, 8000] as const;

export function backoffDelay(attempt: number): number {
  return BACKOFF_MS[Math.min(attempt, BACKOFF_MS.length - 1)];
}

// INVARIANT: a connection only reattaches. It never opens a shell: only the user's New shell does.
export class TerminalConnection {
  private socket: SocketLike | null = null;
  private offset: number | null = null;
  private attempt = 0;
  private cancelRetry: (() => void) | null = null;
  private cancelWakeProbe: (() => void) | null = null;
  private finished = false;
  private size: TerminalSize;
  private firstTicket: string | null;

  constructor(
    private readonly deps: ConnectionDeps,
    private readonly sink: TerminalSink,
    size: TerminalSize,
    firstTicket: string | null,
  ) {
    this.size = size;
    this.firstTicket = firstTicket;
  }

  start(): void {
    this.sink.state({ kind: 'connecting' });
    void this.dial();
  }

  input(data: string | Uint8Array): void {
    if (this.socket?.readyState !== OPEN) return;
    const bytes = typeof data === 'string' ? inputEncoder.encode(data) : data;
    if (bytes.length > TERMINAL_INPUT_QUEUE_BYTES) {
      this.sink.inputRefused('too-large');
      return;
    }
    if (bytes.length > TERMINAL_INPUT_FRAME_BYTES) this.sendFrame({ type: 'input-batch', bytes: bytes.length });
    for (let at = 0; at < bytes.length; at += TERMINAL_INPUT_FRAME_BYTES) {
      this.socket.send(bytes.slice(at, at + TERMINAL_INPUT_FRAME_BYTES));
    }
  }

  resize(size: TerminalSize): void {
    if (size.cols === this.size.cols && size.rows === this.size.rows) return;
    this.size = size;
    this.sendFrame({ type: 'resize', ...size });
  }

  focus(): void {
    this.sendFrame({ type: 'focus' });
  }

  resumeNow(): void {
    if (this.finished) return;
    if (this.cancelRetry) {
      this.cancelRetry();
      this.cancelRetry = null;
      void this.dial();
      return;
    }
    const socket = this.socket;
    if (socket?.readyState !== OPEN || this.cancelWakeProbe) return;
    this.armWakeDeadline(socket);
    this.sendFrame({ type: 'ping' });
  }

  dispose(): void {
    this.finish();
  }

  private sendFrame(frame: ClientFrame): void {
    if (this.socket?.readyState === OPEN) this.socket.send(encodeClientFrame(frame));
  }

  private armWakeDeadline(socket: SocketLike): void {
    this.cancelWakeProbe?.();
    this.cancelWakeProbe = this.deps.schedule(() => {
      this.onClose(socket);
      socket.close();
    }, WAKE_PROBE_MS);
  }

  private clearWakeProbe(): void {
    this.cancelWakeProbe?.();
    this.cancelWakeProbe = null;
  }

  private finish(state?: ConnectionState): void {
    this.finished = true;
    this.clearWakeProbe();
    this.cancelRetry?.();
    this.cancelRetry = null;
    const socket = this.socket;
    this.socket = null;
    socket?.close();
    if (state) this.sink.state(state);
  }

  private async dial(): Promise<void> {
    let ticket: string;
    try {
      ticket = this.firstTicket ?? await this.deps.mintTicket();
    } catch (err) {
      this.onMintFailed(err);
      return;
    }
    this.firstTicket = null;
    if (this.finished) return;
    const socket = this.deps.openSocket(this.deps.socketUrl(ticket));
    socket.binaryType = 'arraybuffer';
    this.socket = socket;
    socket.onopen = () => {
      if (this.socket !== socket) return;
      const hello: ClientFrame = { type: 'hello', ...this.size };
      if (this.offset !== null) hello.resume_from = this.offset;
      socket.send(encodeClientFrame(hello));
    };
    socket.onmessage = (ev) => {
      if (this.socket === socket) this.onMessage(socket, ev);
    };
    socket.onclose = () => this.onClose(socket);
  }

  private onMintFailed(err: unknown): void {
    if (this.finished) return;
    if (isTerminalDisabled(err)) {
      this.finish({ kind: 'disabled' });
      return;
    }
    if (err instanceof ApiError && err.httpCode === 404) {
      this.finish({ kind: 'gone' });
      return;
    }
    this.retry();
  }

  private onMessage(socket: SocketLike, ev: MessageEvent): void {
    if (typeof ev.data !== 'string') {
      if (this.cancelWakeProbe) this.armWakeDeadline(socket);
      const bytes = new Uint8Array(ev.data as ArrayBuffer);
      if (this.offset !== null) this.offset += bytes.length;
      this.sink.write(bytes);
      return;
    }
    const frame = parseServerFrame(ev.data);
    if (!frame) return;
    if (frame.type !== 'pong' && this.cancelWakeProbe) this.armWakeDeadline(socket);
    switch (frame.type) {
      case 'sync':
        if (frame.reset) this.sink.reset();
        this.offset = frame.offset;
        this.attempt = 0;
        this.sink.state({ kind: 'attached' });
        break;
      case 'size':
        this.sink.size({ cols: frame.cols, rows: frame.rows });
        break;
      case 'attachments':
        this.sink.attachments(frame.count);
        break;
      case 'input-refused':
        this.sink.inputRefused(frame.reason);
        break;
      case 'pong':
        this.clearWakeProbe();
        break;
      case 'exit':
        this.finish({ kind: 'ended', cause: frame.cause, status: frame.status });
        break;
    }
  }

  private onClose(socket: SocketLike): void {
    if (this.socket !== socket) return;
    this.socket = null;
    this.clearWakeProbe();
    if (!this.finished) this.retry();
  }

  private retry(): void {
    const attempt = this.attempt;
    this.attempt += 1;
    this.sink.state({ kind: 'reconnecting', attempt: this.attempt });
    this.cancelRetry = this.deps.schedule(() => {
      this.cancelRetry = null;
      void this.dial();
    }, backoffDelay(attempt));
  }
}
