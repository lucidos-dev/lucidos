import { pageState } from '../store/workspaceState';

const markdownParseMsTotal = pageState(0);
const linkifyMsTotal = pageState(0);

export function addMarkdownParseMs(ms: number): void {
  markdownParseMsTotal.current += ms;
}

export function addLinkifyMs(ms: number): void {
  linkifyMsTotal.current += ms;
}

export interface RenderPhaseTotals {
  markdownMs: number;
  linkifyMs: number;
}

export function readRenderPhaseTotals(): RenderPhaseTotals {
  return { markdownMs: markdownParseMsTotal.current, linkifyMs: linkifyMsTotal.current };
}

export interface PerfBaseline {
  start: number;
  md: number;
  link: number;
}

export function currentPerfBaseline(): PerfBaseline {
  return { start: performance.now(), md: markdownParseMsTotal.current, link: linkifyMsTotal.current };
}

export function _resetRenderPhaseTimersForTesting(): void {
  markdownParseMsTotal.current = 0;
  linkifyMsTotal.current = 0;
}
