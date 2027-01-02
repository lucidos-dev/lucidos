import { describe, expect, it, vi } from 'vitest';
import { CDP_ANSWER_MS, readStalledStack, within, type StallCdp } from './stalled-page-stack';

const PAUSE_FRAME = { functionName: 'spinMicrotasks', url: 'http://app/main.js', location: { scriptId: '7', lineNumber: 0, columnNumber: 4 } };

function fakeCdp(failing: ReadonlySet<string>, silent: ReadonlySet<string> = new Set()): { cdp: StallCdp; sent: string[] } {
    const sent: string[] = [];
    let onPaused: Parameters<StallCdp['once']>[1] = () => undefined;
    const cdp: StallCdp = {
        once: (_event, listener) => { onPaused = listener; },
        send: async (method) => {
            sent.push(method);
            if (silent.has(method)) return new Promise(() => undefined);
            if (failing.has(method)) throw new Error(`Protocol error (${method}): Can only perform operation while paused.`);
            if (method === 'Debugger.pause') queueMicrotask(() => onPaused({ callFrames: [PAUSE_FRAME] }));
            if (method === 'Debugger.getScriptSource') return { scriptSource: 'const x = spinMicrotasks();' };
            return {};
        },
    };
    return { cdp, sent };
}

describe('readStalledStack', () => {
    it('names the looping function', async () => {
        const { cdp } = fakeCdp(new Set());
        await expect(readStalledStack(cdp)).resolves.toMatch(/spinMicrotasks/);
    });

    it('still returns the stack when the page is no longer paused at resume', async () => {
        const { cdp, sent } = fakeCdp(new Set(['Debugger.resume']));
        await expect(readStalledStack(cdp)).resolves.toMatch(/spinMicrotasks/);
        expect(sent).toContain('Runtime.terminateExecution');
    });

    it('still returns the stack when the script cannot be terminated', async () => {
        const { cdp } = fakeCdp(new Set(['Runtime.terminateExecution']));
        await expect(readStalledStack(cdp)).resolves.toMatch(/spinMicrotasks/);
    });

    it('returns the stack inside the CDP deadline when cleanup never answers', async () => {
        vi.useFakeTimers();
        try {
            const { cdp } = fakeCdp(new Set(), new Set(['Debugger.resume']));
            const read = within(CDP_ANSWER_MS, readStalledStack(cdp));
            await vi.advanceTimersByTimeAsync(CDP_ANSWER_MS);
            await expect(read).resolves.toMatchObject({ timedOut: false, value: expect.stringMatching(/spinMicrotasks/) });
        } finally {
            vi.useRealTimers();
        }
    });
});
