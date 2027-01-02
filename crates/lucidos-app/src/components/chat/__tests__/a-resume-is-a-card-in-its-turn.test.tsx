// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ChatExchange } from '../ChatExchange';
import type { Exchange, StoredEvent } from '../../../store/thread-events';
import { makeExchange, step } from '../../../store/__tests__/fixtures';

const TS = '2026-01-01T12:00:00Z';
const RESUME: StoredEvent = { type: 'ContinuationStarted', reason: 'user_clicked_continue', created: TS, _eventId: 'resume-1' };

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
});

function mount(exchange: Exchange, isLast = false): void {
  act(() => {
    render(
      <ChatExchange
        exchange={exchange}
        revision={0}
        streamingBuffer=""
        isLast={isLast}
        threadId="tid"
        threadIsCC={true}
        sessionCodingAgent="claude-code"
        threadIdle={true}
        threadAwaitingAnswer={false}
        threadCanceling={false}
      />,
      host,
    );
  });
}

describe('a resume turn', () => {
  it('draws no header of its own, and opens the reply with a resume card', () => {
    mount(makeExchange(RESUME, [
      step(1, { type: 'TextStreamed', text: 'Picking up where I left off.', created: TS, _eventId: 't-1' }),
      step(2, { type: 'ResponseGenerated', text: 'Picking up where I left off.', created: TS, _eventId: 'r-1' }),
    ]));
    expect(host.querySelector('.initiator-panel')).toBeNull();
    const card = host.querySelector('.response-panel .response-body .event-row[data-kind="resume"]');
    expect(card?.querySelector('.event-row-subject')?.textContent).toBe('Resumed');
    expect(card?.querySelector('.event-row-state')?.textContent).toBe('After restart');
    expect(host.querySelector('.response-executor-label')?.textContent).toBe('Claude');
  });

  it('keeps the card when the resumed turn produced nothing', () => {
    mount(makeExchange(RESUME, []));
    expect(host.querySelector('.initiator-panel')).toBeNull();
    const card = host.querySelector('.response-panel .event-row[data-kind="resume"]');
    expect(card?.querySelector('.event-row-subject')?.textContent).toBe('Resumed');
  });

  it('explains what happened under Details', () => {
    mount(makeExchange(RESUME, []));
    const toggle = host.querySelector<HTMLButtonElement>('.event-row[data-kind="resume"] .event-row-fold-toggle');
    expect(toggle?.textContent).toBe('Details');
    act(() => { toggle!.click(); });
    expect(host.querySelector('.event-row[data-kind="resume"]')?.textContent).toContain('You pressed Continue on the stopped reply');
  });

  it('names you when you pressed Continue', () => {
    const pressed: StoredEvent = { ...RESUME, actor: { kind: 'device', device_id: 'my-mac' } };
    mount(makeExchange(pressed, []));
    const card = host.querySelector('.event-row[data-kind="resume"]');
    expect(card?.querySelector('.event-row-state')?.textContent).toBe('You continued');
  });

  it('renders a permission-card follow-up turn truthfully, never as an engine stop', () => {
    const starter: StoredEvent = {
      type: 'ContinuationStarted',
      reason: 'permission_card_answered',
      actor: { kind: 'device', device_id: 'my-mac' },
      created: TS,
      _eventId: 'perm-wake-1',
    };
    const noteText = '[Engine note: permission card answered] The owner picked "Always allow". Access was saved for future runs of the trigger.';
    mount(makeExchange(starter, [
      step(1, { type: 'PromptInjected', mode: 'engine', text: noteText, created: TS, _eventId: 'p-1' }),
    ]));
    const card = host.querySelector('.event-row[data-kind="resume"]');
    expect(card?.querySelector('.event-row-subject')?.textContent).toBe('Continued');
    expect(card?.querySelector('.event-row-state')?.textContent).toBe('You answered the permission card');

    const toggle = card?.querySelector<HTMLButtonElement>('.event-row-fold-toggle');
    act(() => { toggle!.click(); });
    const text = card?.textContent ?? '';
    expect(text).toContain('You answered the permission card above');
    expect(text).not.toContain('Lucidos stopped while this reply was running');
    expect(text).not.toContain('none of its steps had finished');
    expect(text).toContain('What the agent was told');
  });

  it('also renders legacy permission-card wakes without a stamped reason truthfully', () => {
    const legacyStarter: StoredEvent = {
      type: 'ContinuationStarted',
      actor: { kind: 'device', device_id: 'my-mac' },
      created: TS,
      _eventId: 'perm-wake-legacy',
    };
    const noteText = '[Engine note: permission card answered] The owner picked "Always allow". Access was saved for future runs of the trigger.';
    mount(makeExchange(legacyStarter, [
      step(1, { type: 'PromptInjected', mode: 'engine', text: noteText, created: TS, _eventId: 'p-legacy' }),
    ]));
    const card = host.querySelector('.event-row[data-kind="resume"]');
    expect(card?.querySelector('.event-row-subject')?.textContent).toBe('Continued');
    expect(card?.querySelector('.event-row-state')?.textContent).toBe('You answered the permission card');

    const toggle = card?.querySelector<HTMLButtonElement>('.event-row-fold-toggle');
    act(() => { toggle!.click(); });
    const text = card?.textContent ?? '';
    expect(text).toContain('You answered the permission card above');
    expect(text).not.toContain('Lucidos stopped while this reply was running');
    expect(text).not.toContain('none of its steps had finished');
  });

  it('still reports zero finished steps for an actual rerun summary note', () => {
    const noteText = '[Engine note — this is a rerun]\nYour previous attempt at this turn was interrupted by an engine restart.\nNo actions completed before the abort.';
    mount(makeExchange(RESUME, [
      step(1, { type: 'PromptInjected', mode: 'engine', text: noteText, created: TS, _eventId: 'p-rerun' }),
    ]));
    const card = host.querySelector('.event-row[data-kind="resume"]');
    const toggle = card?.querySelector<HTMLButtonElement>('.event-row-fold-toggle');
    act(() => { toggle!.click(); });
    expect(card?.textContent).toContain('Lucidos told the agent that none of its steps had finished.');
  });

  it('does not claim the user pressed Continue on an unreasoned restart-answer boundary', () => {
    const starter: StoredEvent = {
      type: 'ContinuationStarted',
      actor: { kind: 'device', device_id: 'my-mac' },
      created: TS,
      _eventId: 'ask-restart-legacy',
    };
    const noteText = '[Engine note: resumed after restart] The user answered your question during restart.';
    mount(makeExchange(starter, [
      step(1, { type: 'PromptInjected', mode: 'engine', text: noteText, created: TS, _eventId: 'p-ask-restart' }),
    ]));
    const card = host.querySelector('.event-row[data-kind="resume"]');
    const toggle = card?.querySelector<HTMLButtonElement>('.event-row-fold-toggle');
    act(() => { toggle!.click(); });
    const text = card?.textContent ?? '';
    expect(text).toContain('Lucidos stopped while this reply was running');
    expect(text).not.toContain('You pressed Continue');
    expect(text).not.toContain('none of its steps had finished');
  });
});
