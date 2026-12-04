// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';

vi.mock('../../utils/elementVisibility', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../utils/elementVisibility')>()),
  isElementVisible: () => true,
}));
vi.mock('../../components/chat/scrollState', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../components/chat/scrollState')>();
  return { ...actual, stopFollowingBottom: vi.fn(), markRevealScroll: vi.fn(actual.markRevealScroll) };
});
vi.mock('./thread-loading', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./thread-loading')>()),
  ensureWholeThreadLoaded: vi.fn(async () => true),
}));

import { createPainter, type FindPainter } from '@lucidos/find';
import { markRevealScroll } from '../../components/chat/scrollState';
import { clearBand, transcriptTarget } from './transcript-find';
import { freshText, markdownText, transcriptPassages } from './transcript-passages';
import { transcriptRenderRequest } from './transcriptRenderRequest';
import { ensureWholeThreadLoaded } from './thread-loading';
import { collapsedExchanges, collapsedInitiators, detailsExpanded, openSubAgentGroups, stepsExpanded, threadMap } from '../store';
import { makeThreadState } from '../__tests__/thread-events-helpers';
import type { ThreadEvent } from '../thread-events';

Range.prototype.getBoundingClientRect = () => new DOMRect(0, 0, 10, 10);
Element.prototype.scrollIntoView = () => {};

const ID = 'thread-1';

const blocks = (text: string) => text.split('\u0000').map((b) => b.trim()).filter(Boolean);

function thread(events: Array<[number, ThreadEvent]>, over: { hasOlderEvents?: boolean } = {}) {
  const state = { ...makeThreadState(new Map(events)), ...over };
  threadMap.value = new Map([[ID, state]]);
  return state;
}

const conversation: Array<[number, ThreadEvent]> = [
  [1, { type: 'MessageReceived', text: 'Where is the apple?' } as ThreadEvent],
  [2, { type: 'TextStreamed', text: 'The **apple** is on the table.\n\n- one apple pie' } as ThreadEvent],
  [3, { type: 'MessageReceived', text: 'And the pear?' } as ThreadEvent],
  [4, { type: 'TextStreamed', text: 'No pear here.' } as ThreadEvent],
];

function recordingPainter(): FindPainter & { painted: Array<{ ranges: string[]; current: number }> } {
  const painted: Array<{ ranges: string[]; current: number }> = [];
  return {
    painted,
    paint: (ranges, current) => painted.push({ ranges: ranges.map((r) => r.toString()), current }),
    clear: () => painted.push({ ranges: [], current: -1 }),
  };
}

function drawTurns() {
  document.body.innerHTML = `<div class="thread-view"><div class="thread-content">
    <div class="chat-exchange" data-thread-id="${ID}" data-user-seq="1">
      <div class="initiator-panel"><div class="initiator-body"><div class="user-bubble"><div class="markdown-content"><p>Where is the apple?</p></div></div></div></div>
      <div class="response-chunk" data-text-seq="2"><p>The <strong>apple</strong> is on the table.</p><ul><li>one apple pie</li></ul></div>
    </div>
    <div class="chat-exchange" data-thread-id="${ID}" data-user-seq="3">
      <div class="initiator-panel"><div class="initiator-body"><div class="markdown-content"><p>And the pear?</p></div></div></div>
      <div class="response-chunk" data-text-seq="4"><p>No pear here.</p></div>
      <div class="side-question"><div class="user-bubble"><div class="markdown-content"><p>an apple aside</p></div></div></div>
    </div>
  </div></div>`;
}

beforeEach(() => {
  transcriptTarget(ID, recordingPainter()).clear();
  document.body.innerHTML = '';
  collapsedExchanges.value = new Set();
  transcriptRenderRequest.value = null;
  vi.mocked(ensureWholeThreadLoaded).mockClear();
});

describe('transcriptPassages', () => {
  it('reads every user message and reply chunk, in order, as drawn text', () => {
    const passages = transcriptPassages(thread(conversation), freshText);
    expect(passages.map((p) => [p.userSeq, p.unfold, blocks(p.text)])).toEqual([
      [1, { initiator: true }, ['Where is the apple?']],
      [1, {}, ['The apple is on the table.', 'one apple pie']],
      [3, { initiator: true }, ['And the pear?']],
      [3, {}, ['No pear here.']],
    ]);
  });

  it('skips the engine message that opened a successor session, which its session card folds', () => {
    const opening = 'Carry on from the handoff.';
    const handoff = { kind: 'handoff', checkpoint: 'plan-approval', message: opening };
    const passages = transcriptPassages(thread([
      [1, { type: 'MessageReceived', channel: 'claude_code', text: opening, origin: { kind: 'engine', reason: { kind: 'successor_session' } } } as ThreadEvent],
      [2, { type: 'SessionStarted', session_id: 's2', channel: 'claude_code', continuity: handoff } as ThreadEvent],
      [3, { type: 'CodingAgentTextStreamed', channel: 'claude_code', text: 'Picking up.' } as ThreadEvent],
    ]), freshText);
    expect(passages.map((p) => p.where.selector)).toEqual(['.response-chunk[data-text-seq="3"]']);
  });
});

describe('markdownText', () => {
  it('drops the markup and keeps blocks apart', () => {
    expect(blocks(markdownText('A *b*\n\n# c'))).toEqual(['A b', 'c']);
  });
});

describe('the transcript target', () => {
  it('counts the whole thread, drawn or not, and moves nothing while typing', async () => {
    thread(conversation);
    const painter = recordingPainter();
    const result = await transcriptTarget(ID, painter).run('apple');
    expect(result).toEqual({ total: 3, current: 0, capped: false });
    expect(transcriptRenderRequest.value).toBeNull();
  });

  it('fetches history it has not loaded, once per session', async () => {
    thread(conversation, { hasOlderEvents: true });
    const target = transcriptTarget(ID, recordingPainter());
    await target.run('apple');
    await target.run('apples');
    expect(ensureWholeThreadLoaded).toHaveBeenCalledTimes(1);
  });

  it('holds a step until the history it asked for has folded in', async () => {
    thread(conversation, { hasOlderEvents: true });
    drawTurns();
    let land!: (added: boolean) => void;
    vi.mocked(ensureWholeThreadLoaded).mockImplementationOnce(() => new Promise((resolve) => { land = resolve; }));
    const target = transcriptTarget(ID, recordingPainter());
    void target.run('apple');
    let stepped = false;
    const step = target.run('apple', 1).then(() => { stepped = true; });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(stepped, 'the fold would put a scrolled step back').toBe(false);
    expect(transcriptRenderRequest.value, 'the step has not asked for its turn while the fold runs').toBeNull();
    land(false);
    await step;
    expect(stepped).toBe(true);
    expect(ensureWholeThreadLoaded).toHaveBeenCalledTimes(1);
  });

  it('marks the scroll a step makes, so the transcript does not undo it as the reader scrolling', async () => {
    thread(conversation);
    drawTurns();
    vi.mocked(markRevealScroll).mockClear();
    const target = transcriptTarget(ID, recordingPainter());
    await target.run('apple');
    await target.run('apple', 1);
    expect(markRevealScroll).toHaveBeenCalledWith(document.querySelector('.thread-content'));
  });

  it('lets an unfolding roll finish before it measures the match', async () => {
    thread(conversation);
    drawTurns();
    const turn = document.querySelector<HTMLElement>('.chat-exchange[data-user-seq="1"]')!;
    let rolled = false;
    const roll = new Promise<void>((resolve) => setTimeout(() => { rolled = true; resolve(); }, 30));
    Object.assign(turn, { getAnimations: () => [{ finished: roll }] });
    const measured: boolean[] = [];
    const plain = Range.prototype.getBoundingClientRect;
    Range.prototype.getBoundingClientRect = function (this: Range) {
      measured.push(rolled);
      return plain.call(this);
    };
    try {
      const target = transcriptTarget(ID, recordingPainter());
      await target.run('apple');
      await target.run('apple', 1);
    } finally {
      Range.prototype.getBoundingClientRect = plain;
    }
    expect(measured.length).toBeGreaterThan(0);
    expect(measured.every(Boolean)).toBe(true);
  });

  it('highlights the drawn matches as the reader types', async () => {
    thread(conversation);
    drawTurns();
    const painter = recordingPainter();
    await transcriptTarget(ID, painter).run('apple');
    expect(painter.painted[painter.painted.length - 1]).toEqual({ ranges: ['apple', 'apple', 'apple'], current: -1 });
  });

  it('drops a painted match when a transcript update inserts text inside its live range', async () => {
    thread(conversation);
    drawTurns();
    const paragraph = document.querySelector('.response-chunk p')!;
    paragraph.innerHTML = 'The <strong>ap</strong><em>ple</em> is on the table.';
    let painted: Range[] = [];
    const target = transcriptTarget(ID, {
      paint: (ranges) => { painted = ranges; },
      clear: () => { painted = []; },
    });
    await target.run('apple');
    expect(painted.map(String)).toEqual(['apple', 'apple', 'apple']);

    paragraph.querySelector('em')!.before(document.createTextNode('now the doc'));
    await Promise.resolve();

    expect(painted.map(String)).toEqual(['apple', 'apple']);

    const remounted = paragraph.cloneNode() as HTMLElement;
    remounted.textContent = 'The apple is back.';
    paragraph.replaceWith(remounted);
    await target.run('apple');
    expect(painted.map(String)).toEqual(['apple', 'apple', 'apple']);
    expect(painted[1].startContainer).toBe(remounted.firstChild);

    target.clear();
    remounted.textContent = 'Another apple.';
    await Promise.resolve();
    expect(painted).toEqual([]);
  });

  it('a step asks for its turn, unfolds it, and marks the occurrence it counted', async () => {
    thread(conversation);
    drawTurns();
    collapsedExchanges.value = new Set([`${ID}:1`]);
    const painter = recordingPainter();
    const target = transcriptTarget(ID, painter);
    await target.run('apple');
    const first = await target.run('apple', 1);
    expect(first).toEqual({ total: 3, current: 1, capped: false });
    expect(transcriptRenderRequest.value).toMatchObject({ threadId: ID });
    expect(collapsedExchanges.value.has(`${ID}:1`)).toBe(false);
    expect(painter.painted[painter.painted.length - 1]?.current).toBe(0);

    const third = await target.run('apple', 1).then(() => target.run('apple', 1));
    expect(third?.current).toBe(3);
    expect(painter.painted[painter.painted.length - 1]?.current).toBe(2);
    expect((await target.run('apple', 1))?.current).toBe(1);
  });

  it('finds a message drawn as a plain panel, and leaves uncounted text unpainted', async () => {
    thread(conversation);
    drawTurns();
    const painter = recordingPainter();
    const target = transcriptTarget(ID, painter);
    expect(await target.run('pear', 1)).toEqual({ total: 2, current: 1, capped: false });
    expect(painter.painted[painter.painted.length - 1]).toEqual({ ranges: ['pear', 'pear'], current: 0 });
    await target.run('apple');
    expect(painter.painted[painter.painted.length - 1].ranges).toHaveLength(3);
  });

  it('turns the full response on only for a chunk that needs it, and hands it back on close', async () => {
    const ref = { request_event_id: 'm1' };
    thread([
      [1, { type: 'MessageReceived', text: 'Go' } as ThreadEvent],
      [2, { type: 'TextStreamed', text: 'An early apple.', ...ref } as ThreadEvent],
      [3, { type: 'ToolCalled', name: 'read_file', args: { path: 'a.md' }, ...ref } as ThreadEvent],
      [4, { type: 'ToolResult', name: 'read_file', result: 'ok', ...ref } as ThreadEvent],
      [5, { type: 'TextStreamed', text: 'The last word.', ...ref } as ThreadEvent],
    ]);
    const passages = transcriptPassages(threadMap.value.get(ID)!, freshText);
    expect(passages.filter((p) => p.where.selector.startsWith('.response-chunk')).map((p) => [p.where.selector, p.unfold]))
      .toEqual([['.response-chunk[data-text-seq="2"]', { details: true }], ['.response-chunk[data-text-seq="5"]', {}]]);

    document.body.innerHTML = `<div class="chat-exchange" data-thread-id="${ID}" data-user-seq="1">
      <div class="response-chunk" data-text-seq="2"><p>An early apple.</p></div></div>`;
    detailsExpanded.value = false;
    const target = transcriptTarget(ID, recordingPainter());
    await target.run('apple', 1);
    expect(detailsExpanded.value).toBe(true);
    target.clear();
    expect(detailsExpanded.value, 'the reader\'s setting comes back').toBe(false);
  });

  it('finds a question card\'s option, and unfolds the card to step to it', async () => {
    thread([
      [1, { type: 'MessageReceived', text: 'Plan it' } as ThreadEvent],
      [2, {
        type: 'UserQuestionAsked', tool_use_id: 'q1', question: 'Approve?', multi_select: false,
        options: [{ id: 'a', label: 'Approve', description: 'Approves the plan.' }],
      } as ThreadEvent],
    ]);
    document.body.innerHTML = `<div class="chat-exchange" data-thread-id="${ID}" data-user-seq="2">
      <div class="initiator-panel"><div class="initiator-body"><div class="question-body">
        <div class="question-text markdown-content"><p>Approve?</p></div>
        <div class="question-options"><button class="question-option">
          <span class="question-option-label">Approve</span><span class="question-option-desc">Approves the plan.</span>
        </button></div>
      </div></div></div></div>`;
    collapsedInitiators.value = new Set([`${ID}:2`]);
    const painter = recordingPainter();
    const target = transcriptTarget(ID, painter);
    expect(await target.run('approves')).toEqual({ total: 1, current: 0, capped: false });
    expect(await target.run('approves', 1)).toEqual({ total: 1, current: 1, capped: false });
    expect(collapsedInitiators.value.has(`${ID}:2`)).toBe(false);
    expect(painter.painted[painter.painted.length - 1]).toEqual({ ranges: ['Approves'], current: 0 });
  });

  it('turns steps on and opens a sub-agent group for a step row, and hands the setting back on close', async () => {
    thread([
      [1, { type: 'MessageReceived', text: 'Go' } as ThreadEvent],
      [2, { type: 'CodingAgentToolCalled', name: 'Agent', args: { description: 'Review' }, tool_use_id: 'ag' } as ThreadEvent],
      [3, { type: 'CodingAgentToolCalled', name: 'Grep', args: { pattern: 'needle' }, tool_use_id: 'c1', parent_tool_use_id: 'ag' } as ThreadEvent],
      [4, { type: 'CodingAgentToolResult', name: '', result: 'ok', tool_use_id: 'c1', parent_tool_use_id: 'ag' } as ThreadEvent],
      [5, { type: 'CodingAgentToolResult', name: '', result: 'ok', tool_use_id: 'ag' } as ThreadEvent],
    ]);
    document.body.innerHTML = `<div class="chat-exchange" data-thread-id="${ID}" data-user-seq="1">
      <div class="inline-step" data-find-row="3"><button class="step-main"><span class="step-description">Search 'needle'</span></button></div>
    </div>`;
    stepsExpanded.value = false;
    openSubAgentGroups.value = new Set();
    const target = transcriptTarget(ID, recordingPainter());
    expect(await target.run('needle', 1)).toEqual({ total: 1, current: 1, capped: false });
    expect(stepsExpanded.value).toBe(true);
    expect(openSubAgentGroups.value.has('ag')).toBe(true);
    target.clear();
    expect(stepsExpanded.value, 'the reader\'s setting comes back').toBe(false);
    expect(openSubAgentGroups.value.has('ag'), 'a fold the step opened stays open').toBe(true);
  });

  it('never changes the transcript\'s markup', async () => {
    thread(conversation);
    drawTurns();
    const before = document.body.innerHTML;
    const target = transcriptTarget(ID, createPainter(() => false));
    await target.run('apple');
    await target.run('apple', 1);
    target.clear();
    expect(document.body.innerHTML).toBe(before);
  });

  it('reports no matches as zero of zero', async () => {
    thread(conversation);
    expect(await transcriptTarget(ID, recordingPainter()).run('banana')).toEqual({ total: 0, current: 0, capped: false });
  });
});

describe('clearBand', () => {
  const box = (el: Element, top: number, bottom: number) => {
    el.getBoundingClientRect = () => new DOMRect(0, top, 100, bottom - top);
  };

  it('is the transcript\'s box less the find bar over its top and the prompt over its bottom', () => {
    document.body.innerHTML = `<div class="pane">
      <div class="thread-view-clip"><div class="thread-view">
        <div class="find-bar-slot"></div>
        <div class="thread-content-wrap"><div class="thread-content"></div></div>
      </div></div>
      <div class="prompt-area"></div>
    </div>`;
    const scroller = document.querySelector<HTMLElement>('.thread-content')!;
    box(scroller, 0, 800);
    box(document.querySelector('.find-bar-slot')!, 60, 160);
    box(document.querySelector('.prompt-area')!, 650, 800);
    expect(clearBand(scroller)).toEqual({ top: 160, bottom: 650 });
  });

  it('is the transcript\'s own box where nothing floats over it, as on desktop', () => {
    document.body.innerHTML = `<div class="pane">
      <div class="thread-view-clip"><div class="thread-view">
        <div class="find-bar-slot"></div>
        <div class="thread-content-wrap"><div class="thread-content"></div></div>
      </div></div>
      <div class="prompt-area"></div>
    </div>`;
    const scroller = document.querySelector<HTMLElement>('.thread-content')!;
    box(scroller, 100, 600);
    box(document.querySelector('.find-bar-slot')!, 50, 100);
    box(document.querySelector('.prompt-area')!, 600, 700);
    expect(clearBand(scroller)).toEqual({ top: 100, bottom: 600 });
  });
});
