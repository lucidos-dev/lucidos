import { useCallback } from 'preact/hooks';
import { getRemPx } from '../../utils/dom';
import { workspaceSet, workspaceState } from '../../store/workspaceState';

const pending = workspaceSet<HTMLSpanElement>();
const flushScheduled = workspaceState(() => false);

function queueChip(chip: HTMLSpanElement): () => void {
    pending.add(chip);
    if (!flushScheduled.current) {
        flushScheduled.current = true;
        queueMicrotask(() => {
            flushScheduled.current = false;
            flushContextChipWidths();
        });
    }
    return () => { pending.delete(chip); };
}

function readTrial(chip: HTMLSpanElement) {
    const style = getComputedStyle(chip);
    const maxWidth = parseFloat(style.maxWidth);
    return { chip, style, trialWidth: Number.isFinite(maxWidth) && maxWidth > 0 ? `${maxWidth}px` : '' };
}

function readFit(range: Range, { chip, style }: ReturnType<typeof readTrial>) {
    range.selectNodeContents(chip);
    const rects = range.getClientRects();
    if (rects.length <= 1) return { chip, lines: rects.length, widthPx: null };
    const offset = chip.offsetWidth;
    const scaleX = offset > 0 ? chip.getBoundingClientRect().width / offset : 1;
    let maxLine = 0;
    for (let i = 0; i < rects.length; i++) maxLine = Math.max(maxLine, rects[i].width / scaleX);
    const chrome = parseFloat(style.paddingLeft) + parseFloat(style.paddingRight)
        + parseFloat(style.borderLeftWidth) + parseFloat(style.borderRightWidth);
    return { chip, lines: rects.length, widthPx: Math.ceil(maxLine) + chrome + 1 };
}

export function flushContextChipWidths(): void {
    if (!pending.size) return;
    const chips = [...pending].filter(chip => chip.isConnected);
    pending.clear();
    if (!chips.length) return;

    const trials = chips.map(readTrial);
    for (const { chip, trialWidth } of trials) chip.style.width = trialWidth;

    const range = document.createRange();
    const fits = trials.map(trial => readFit(range, trial));
    const rem = getRemPx();
    for (const { chip, widthPx } of fits) chip.style.width = widthPx === null ? '' : `${widthPx / rem}rem`;

    const reset = fits.filter(({ chip, lines, widthPx }) => {
        if (widthPx === null) return false;
        range.selectNodeContents(chip);
        return range.getClientRects().length > lines;
    });
    for (const { chip } of reset) chip.style.width = '';
}

export function ContextChip({ name }: { name: string }) {
    const fitOnCommit = useCallback((chip: HTMLSpanElement | null) => {
        if (chip) return queueChip(chip);
    }, [name]);
    return <span ref={fitOnCommit} class="label thread-row-context">{name}</span>;
}
