// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ContextChip, flushContextChipWidths } from './ContextChip';

const MAX = '112px';
const REM = '20px';
const PADDING = '5px';
const BORDER = '1px';

function layout(host: HTMLElement) {
    let chip: HTMLElement;
    const chips = () => [...host.querySelectorAll('span')];
    const widthsAtRead: string[][] = [];
    const range = document.createRange();
    range.selectNodeContents = node => { chip = node as HTMLElement; };
    const ranges = vi.fn(() => {
        widthsAtRead.push(chips().map(el => el.style.width));
        const trial = chip.style.width === MAX;
        const widths = chip.textContent === 'Short' ? [24]
            : chip.textContent === 'Falls back' && !trial ? [60, 35, 10] : [82, 73];
        return widths.map(width => ({ width })) as unknown as DOMRectList;
    });
    range.getClientRects = ranges;
    vi.spyOn(document, 'createRange').mockReturnValue(range);
    vi.spyOn(window, 'getComputedStyle').mockImplementation(() => ({
        fontSize: REM, maxWidth: MAX, paddingLeft: PADDING, paddingRight: PADDING,
        borderLeftWidth: BORDER, borderRightWidth: BORDER,
    }) as CSSStyleDeclaration);
    return { ranges, chips, widthsAtRead };
}

describe('ContextChip', () => {
    let host: HTMLElement;

    beforeEach(() => {
        host = document.createElement('div');
        document.body.append(host);
    });

    afterEach(() => {
        render(null, host);
        host.remove();
        vi.restoreAllMocks();
    });

    it('measures full batches and only then resets a candidate that adds a line', async () => {
        const { chips, widthsAtRead } = layout(host);
        render(<><ContextChip name="Long context" /><ContextChip name="Falls back" /></>, host);
        await Promise.resolve();
        const pixels = 82 + 2 * (parseFloat(PADDING) + parseFloat(BORDER)) + 1;
        const fitted = `${pixels / parseFloat(REM)}rem`;
        expect(widthsAtRead).toEqual([[MAX, MAX], [MAX, MAX], [fitted, fitted], [fitted, fitted]]);
        expect(chips().map(chip => chip.style.width)).toEqual([fitted, '']);
    });

    it('reads only the latest text and clears the width when the chip no longer wraps', () => {
        const { chips, ranges } = layout(host);
        render(<ContextChip name="Long context" />, host);
        flushContextChipWidths();
        const [chip] = chips();
        expect(chip.style.width).toMatch(/rem$/);
        ranges.mockClear();
        render(<ContextChip name="Falls back" />, host);
        render(<ContextChip name="Short" />, host);
        flushContextChipWidths();
        expect(chips()[0]).toBe(chip);
        expect(chip.style.width).toBe('');
        expect(ranges).toHaveBeenCalledTimes(1);
    });

    it('does not fit an unmounted chip or a chip in a disconnected host', async () => {
        const { chips, ranges } = layout(host);
        render(<ContextChip name="Long context" />, host);
        const [removed] = chips();
        render(null, host);
        host.remove();
        render(<ContextChip name="New context" />, host);
        await Promise.resolve();
        expect(ranges).not.toHaveBeenCalled();
        expect(removed.style.width).toBe('');
        expect(chips()[0].style.width).toBe('');
    });
});
