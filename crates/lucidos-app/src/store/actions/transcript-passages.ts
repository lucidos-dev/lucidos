
import { render, type ComponentChildren } from 'preact';
import { collectPageText } from '@lucidos/find';
import { computeExchanges } from '../thread-events/exchange-grouping';
import {
  drawsInitiatorPanel, exchangeEngineLimitDetail, exchangeKey, exchangeUserMessage, findCommandPermissionResolution, findMcpPermissionResolution,
  findPermissionResolution, findQuestionAnswer, isUserBubbleEvent, type Exchange,
} from '../thread-events/exchange';
import { exchangeError } from '../thread-events/exchange-anchors';
import { exchangeResponseEvents, scriptRetryCopy } from '../thread-events/exchange-render';
import type { ThreadState } from '../thread-events/thread-meta';
import type { ResponseEvent } from '../types';
import type { JudgeFailureInfo } from '../../generated/thread-event-wire';
import type { SideQuestion } from '../sideQuestions';
import { getCollapsedVisibleEvents, headClampApplies, isMeaningfulText } from '../event-rendering';
import { markdownEngine, renderMarkdown, renderMarkdownInline } from '../../utils/renderMarkdown';
import { QUESTION_SUPERSEDED_NOTE, typedAnswerText } from '../../components/chat/QuestionCard';
import {
  engineAnswerNote, engineResolutionNote, JUDGE_FAILURE_NOTICE_TITLE, renderCommandQuestion, renderMcpQuestion, renderQuestion,
} from '../../components/chat/PermissionCard';
import { stepRowText, waitDetail } from '../../components/chat/chat-exchange-parts';
import { agentExitReason } from '../../components/chat/agentExitCopy';

export interface Unfold {
  initiator?: true;
  details?: true;
  steps?: true;
  subAgent?: string;
  sideQuestion?: string;
}

export interface TranscriptPassage {
  key: string;
  userSeq: number;
  where: { selector: string; nth?: number; inFeed?: true };
  unfold: Unfold;
  text: string;
}

export interface PassageText {
  markdown(md: string): string;
  inlineMarkdown(md: string): string;
  drawing(key: string, draw: () => ComponentChildren): string;
}

let parseDoc: Document | null = null;

function parseRoot(): HTMLElement {
  parseDoc ??= document.implementation.createHTMLDocument('');
  return parseDoc.body;
}

function htmlText(html: string): string {
  const root = parseRoot();
  root.innerHTML = html;
  return collectPageText(root, 'markup').text;
}

function drawingText(draw: ComponentChildren): string {
  const root = parseRoot();
  root.replaceChildren();
  render(draw, root);
  const { text } = collectPageText(root, 'markup');
  render(null, root);
  return text;
}

export const markdownText = (md: string): string => htmlText(renderMarkdown(md));

export const freshText: PassageText = {
  markdown: markdownText,
  inlineMarkdown: (md) => htmlText(renderMarkdownInline(md)),
  drawing: (_key, draw) => drawingText(draw()),
};

export function cachedText(cache: Map<string, string>): PassageText {
  const once = (key: string, read: () => string) => {
    let text = cache.get(key);
    if (text === undefined) cache.set(key, (text = read()));
    return text;
  };
  return {
    markdown: (md) => once(`md:${formatted()}:${md}`, () => freshText.markdown(md)),
    inlineMarkdown: (md) => once(`inline:${formatted()}:${md}`, () => freshText.inlineMarkdown(md)),
    drawing: (key, draw) => once(`drawing:${key}`, () => freshText.drawing(key, draw)),
  };
}

const formatted = (): boolean => markdownEngine.peek() !== null;

const css = (value: string | number) => `"${String(value).replace(/["\\]/g, '\\$&')}"`;

const USER_MESSAGE = '.initiator-panel .initiator-body .markdown-content';

export function transcriptPassages(
  thread: ThreadState,
  read: PassageText,
  sideQuestions: readonly SideQuestion[] = [],
): TranscriptPassage[] {
  const exchanges = computeExchanges(thread);
  const owned = sideQuestionsByTurn(exchanges, sideQuestions);
  const passages: TranscriptPassage[] = [];
  for (const [i, exchange] of exchanges.entries()) {
    const at = { key: exchangeKey(exchange), userSeq: exchange.userSeq };
    const add = (where: TranscriptPassage['where'], unfold: Unfold, text: string) => {
      if (text.trim()) passages.push({ ...at, where, unfold, text });
    };
    if (exchange.userEvent.type === 'ScriptTriggerRetryFinished') {
      const { outcome } = exchange.userEvent;
      const text = scriptRetryCopy(outcome);
      if (outcome.kind === 'success') add({ selector: '.response-content' }, {}, read.markdown(text));
      else add({ selector: '.exchange-error > p' }, {}, text);
    } else {
      if (drawsInitiatorPanel(exchange)) initiatorPassages(exchange, read, add);
      responsePassages(exchange, read, add);
    }
    for (const card of owned.get(i) ?? []) sideQuestionPassages(card, read, add);
  }
  return passages;
}

type Add = (where: TranscriptPassage['where'], unfold: Unfold, text: string) => void;

const INITIATOR: Unfold = { initiator: true };

function initiatorPassages(exchange: Exchange, read: PassageText, add: Add): void {
  const ev = exchange.userEvent;
  if (isUserBubbleEvent(ev)) {
    add({ selector: USER_MESSAGE }, INITIATOR, read.markdown(exchangeUserMessage(exchange)));
    return;
  }
  switch (ev.type) {
    case 'UserQuestionAsked': {
      if (ev.permission_request && !ev.multi_select) {
        engineQuestionPassages(exchange, ev, read, add);
        return;
      }
      const card = '.initiator-body .question-body';
      add({ selector: `${card} .question-text` }, INITIATOR, read.markdown(ev.question));
      const options = ev.options ?? [];
      for (const [nth, option] of options.entries()) {
        add({ selector: `${card} .question-option-label`, nth }, INITIATOR, option.label);
      }
      for (const [nth, option] of options.filter((o) => o.description).entries()) {
        add({ selector: `${card} .question-option-desc`, nth }, INITIATOR, read.inlineMarkdown(option.description!));
      }
      const answer = findQuestionAnswer(exchange, ev.tool_use_id)?.answer;
      const typed = answer ? typedAnswerText(answer) : exchange.typedAnswer?.text;
      if (typed) add({ selector: `${card} .question-freetext-text` }, INITIATOR, read.markdown(typed));
      if (answer?.kind === 'Superseded') {
        add({ selector: `${card} .question-superseded-note` }, INITIATOR, QUESTION_SUPERSEDED_NOTE);
      }
      return;
    }
    case 'CodingAgentPermissionRequest':
      permissionPassages(ev.request_id, findPermissionResolution(exchange, ev.request_id), read,
        () => renderQuestion(ev.tool_name, ev.summary, ev.input), add);
      return;
    case 'CommandPermissionRequested':
      permissionPassages(ev.request_id, findCommandPermissionResolution(exchange, ev.request_id), read,
        () => renderCommandQuestion(ev.command, ev.summary), add, ev.judge_failure);
      return;
    case 'McpPermissionRequested':
      permissionPassages(ev.request_id, findMcpPermissionResolution(exchange, ev.request_id), read,
        () => renderMcpQuestion(ev.server_name, ev.tool_name, ev.arguments_summary), add);
      return;
  }
}

function engineQuestionPassages(
  exchange: Exchange,
  ev: Extract<Exchange['userEvent'], { type: 'UserQuestionAsked' }>,
  read: PassageText,
  add: Add,
): void {
  const card = `.initiator-body .permission-body[data-tool-use-id=${css(ev.tool_use_id)}]`;
  add({ selector: `${card} > .permission-text .question-text` }, INITIATOR, read.markdown(ev.question));
  const request = ev.permission_request;
  judgeFailurePassages(card, request?.judge_failure, add);
  const answer = findQuestionAnswer(exchange, ev.tool_use_id)?.answer;
  const typed = answer ? typedAnswerText(answer) : exchange.typedAnswer?.text;
  if (typed) add({ selector: `${card} .question-freetext-text` }, INITIATOR, read.markdown(typed));
  const note = request && engineAnswerNote(answer, request);
  if (note) add({ selector: `${card} > .permission-resolution-note` }, INITIATOR, note);
}

function permissionPassages(
  requestId: string,
  resolved: { allowed: boolean; reason?: string } | undefined,
  read: PassageText,
  question: () => ComponentChildren,
  add: Add,
  judgeFailure?: JudgeFailureInfo,
): void {
  const card = `.initiator-body .permission-body[data-request-id=${css(requestId)}]`;
  add({ selector: `${card} > .permission-text` }, INITIATOR, read.drawing(`permission:${requestId}`, question));
  judgeFailurePassages(card, judgeFailure, add);
  const note = engineResolutionNote(resolved);
  if (note) add({ selector: `${card} > .permission-resolution-note` }, INITIATOR, note);
}

function judgeFailurePassages(card: string, failure: JudgeFailureInfo | undefined, add: Add): void {
  if (!failure) return;
  const copy = `${card} .judge-fail-notice-copy`;
  add({ selector: `${copy} > strong` }, INITIATOR, JUDGE_FAILURE_NOTICE_TITLE);
  add({ selector: `${copy} > p` }, INITIATOR, failure.reason);
}

type StepEvent = Extract<ResponseEvent, { type: 'step' }>;

function responsePassages(exchange: Exchange, read: PassageText, add: Add): void {
  const events = exchangeResponseEvents(exchange, false, true);
  const shownWithoutDetails = headClampApplies(events, false) ? null : new Set(getCollapsedVisibleEvents(events));
  for (const event of events) {
    const details: Unfold = shownWithoutDetails !== null && !shownWithoutDetails.has(event) ? { details: true } : {};
    if (event.type === 'text') {
      if (!isMeaningfulText(event) || event.seq === undefined) continue;
      const seqs = (event.pieces ?? [{ seq: event.seq }]).flatMap((p) => (p.seq === undefined ? [] : [p.seq]));
      const selector = seqs.map((seq) => `.response-chunk[data-text-seq=${css(seq)}]`).join(', ');
      add({ selector }, details, read.markdown(event.md));
    } else if (event.type === 'step') {
      stepPassages(event, { ...details, steps: true }, add);
      for (const child of event.children ?? []) {
        stepPassages(child, { ...details, steps: true, subAgent: event.tool_use_id }, add);
      }
    } else if (event.seq !== undefined) {
      markerPassages(event, findRow(event.seq), add);
    }
  }
  const limit = exchangeEngineLimitDetail(exchange);
  if (limit) add({ selector: '.exchange-engine-limit > .authored-html' }, {}, read.markdown(limit));
  const error = exchangeError(exchange);
  if (error) add({ selector: '.exchange-error > p', nth: 0 }, {}, error.message);
  if (error?.agentExit) add({ selector: '.exchange-error-reason' }, {}, agentExitReason(error.agentExit));
}

const findRow = (seq: number) => `[data-find-row=${css(seq)}]`;

function markerPassages(event: ResponseEvent, row: string, add: Add): void {
  if (event.type === 'checkpoint') {
    add({ selector: `${row} .step-note-summary` }, {}, event.summary);
    add({ selector: `${row} .step-note-detail` }, {}, event.command);
  } else if (event.type === 'spoken_reply') {
    add({ selector: `${row} .spoken-reply-words` }, {}, event.text);
  } else if (event.type === 'event_wait') {
    add({ selector: `${row} .event-row-detail` }, {}, waitDetail(event.reason));
  }
}

function stepPassages(step: StepEvent, unfold: Unfold, add: Add): void {
  if (step.seq === undefined) return;
  const row = `${findRow(step.seq)} > .step-main`;
  const { description, detail } = stepRowText(step);
  add({ selector: `${row} > .step-description` }, unfold, description);
  add({ selector: `${row} > .step-detail` }, unfold, detail);
}

function sideQuestionsByTurn(exchanges: Exchange[], cards: readonly SideQuestion[]): Map<number, SideQuestion[]> {
  const byTurn = new Map<number, SideQuestion[]>();
  if (exchanges.length === 0) return byTurn;
  for (const card of cards) {
    let turn = 0;
    if (card.afterSeq !== null) {
      for (const [i, exchange] of exchanges.entries()) if (exchange.userSeq <= card.afterSeq) turn = i;
    } else {
      turn = exchanges.length - 1;
    }
    byTurn.set(turn, [...(byTurn.get(turn) ?? []), card]);
  }
  return byTurn;
}

function sideQuestionPassages(card: SideQuestion, read: PassageText, add: Add): void {
  const root = `.side-question-card[data-side-question-id=${css(card.id)}]`;
  const unfold: Unfold = card.dismissed ? { sideQuestion: card.id } : {};
  add({ selector: `${root} .side-question-question > .markdown-content`, inFeed: true }, unfold, read.markdown(card.question));
  if (card.status === 'answered') {
    add({ selector: `${root} .side-question-answer`, inFeed: true }, unfold, read.markdown(card.answer));
  } else if (card.status === 'failed') {
    add({ selector: `${root} .side-question-error`, inFeed: true }, unfold, card.error);
  }
}
