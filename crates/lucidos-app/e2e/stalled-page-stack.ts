export const CDP_ANSWER_MS = 10_000;
const CLEANUP_MS = 2_000;

type Timed<T> = { timedOut: false; value: T } | { timedOut: true };

export async function within<T>(ms: number, work: Promise<T>): Promise<Timed<T>> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const expired = new Promise<{ timedOut: true }>(resolve => { timer = setTimeout(() => resolve({ timedOut: true }), ms); });
    try {
        return await Promise.race([work.then((value): Timed<T> => ({ timedOut: false, value })), expired]);
    } finally {
        clearTimeout(timer);
    }
}

interface StackFrame { functionName: string; url: string; scriptId: string; lineNumber: number; columnNumber: number }
interface PausedFrame { functionName: string; url: string; location: { scriptId: string; lineNumber: number; columnNumber?: number } }
interface AsyncStack { description?: string; callFrames: StackFrame[]; parent?: AsyncStack }
interface PausedEvent { callFrames: PausedFrame[]; asyncStackTrace?: AsyncStack }

export interface StallCdp {
    send(method: string, params?: object): Promise<unknown>;
    once(event: 'Debugger.paused', listener: (event: PausedEvent) => void): unknown;
}

const pausedToStackFrame = ({ functionName, url, location }: PausedFrame): StackFrame =>
    ({ functionName, url, scriptId: location.scriptId, lineNumber: location.lineNumber, columnNumber: location.columnNumber ?? 0 });

const EXCERPT_BEFORE = 80;
const EXCERPT_AFTER = 120;

async function describeFrame(cdp: StallCdp, frame: StackFrame): Promise<string> {
    const { scriptId, lineNumber, columnNumber } = frame;
    const head = `  at ${frame.functionName || '(anonymous)'} ${frame.url || `script ${scriptId}`}:${lineNumber + 1}:${columnNumber + 1}`;
    const source = await cdp.send('Debugger.getScriptSource', { scriptId }).then(r => (r as { scriptSource: string }).scriptSource, () => null);
    const line = source?.split('\n')[lineNumber];
    if (line === undefined) return head;
    const excerpt = line.slice(Math.max(0, columnNumber - EXCERPT_BEFORE), columnNumber + EXCERPT_AFTER).trim();
    return `${head}\n      ${excerpt}`;
}

async function describeStack(cdp: StallCdp, frames: StackFrame[]): Promise<string> {
    return (await Promise.all(frames.slice(0, 6).map(f => describeFrame(cdp, f)))).join('\n');
}

async function describeAsyncStack(cdp: StallCdp, stack: AsyncStack | undefined): Promise<string> {
    let text = '';
    for (let depth = 0; stack && depth < 4; stack = stack.parent, depth++) {
        text += `\n  --- ${stack.description ?? 'async'} ---\n${await describeStack(cdp, stack.callFrames)}`;
    }
    return text;
}

export async function readStalledStack(cdp: StallCdp): Promise<string> {
    const paused = new Promise<PausedEvent>(resolve => cdp.once('Debugger.paused', resolve));
    await cdp.send('Debugger.pause');
    const stopped = await within(CDP_ANSWER_MS, paused);
    if (stopped.timedOut) return `no stack: the page did not pause in ${CDP_ANSWER_MS / 1000} s, so it is stuck in layout or the browser, not in script`;
    const stack = await describeStack(cdp, stopped.value.callFrames.map(pausedToStackFrame)) + await describeAsyncStack(cdp, stopped.value.asyncStackTrace);
    await within(CLEANUP_MS, releasePage(cdp));
    return stack;
}

async function releasePage(cdp: StallCdp): Promise<void> {
    await cdp.send('Debugger.resume').catch(() => undefined);
    await cdp.send('Runtime.terminateExecution').catch(() => undefined);
}
