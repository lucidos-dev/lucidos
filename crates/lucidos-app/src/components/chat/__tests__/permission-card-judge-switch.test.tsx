// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

vi.mock('../../../store/actions/menu', () => ({
  openCodingAgentAutoAnswerSettings: vi.fn(),
  openCommandJudgeModelSettings: vi.fn(),
}));
vi.mock('../../settings/judgmentBackend', () => ({
  JUDGMENT_MODEL_KEY: { 'command-guard': 'model_command_judge' },
}));
vi.mock('../../settings/useBackgroundModels', () => ({
  useBackgroundModels: () => ({ row: () => null, error: null, refresh: () => Promise.resolve() }),
}));
const switchCommandJudge = vi.hoisted(() => vi.fn());
vi.mock('../../../store/actions/preferences', () => ({
  currentCodingAgentAutoAnswer: () => false,
  switchCommandJudge,
}));

import { CommandPermissionBody, PermissionBody } from '../PermissionCard';
import type { JudgeFailureInfo } from '../../../generated/thread-event-wire';

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  switchCommandJudge.mockReset();
});

afterEach(() => {
  render(null, host);
  host.remove();
});

const failure: JudgeFailureInfo = {
  reason: 'The selected model is no longer served by its provider.',
  permanent: true,
  suggestion: { model: 'gemini-4-carbon', provider: 'anthropic' },
};

function commandCard(judge_failure: JudgeFailureInfo, resolved?: { allowed: boolean }) {
  return (
    <CommandPermissionBody
      event={{
        request_id: 'r-1', tool_use_id: 't-1', tool_name: 'run_bash',
        command: 'tar -czf backup.tgz data/logs', summary: 'x', grant_offer: {}, judge_failure,
      }}
      resolved={resolved}
    />
  );
}

const switchButton = () => host.querySelector<HTMLButtonElement>('.judge-fail-notice-actions .judge-switch-btn');

describe('the Switch judge button on a judge-failure notice', () => {
  it('sits last in the notice row and switches to the offered model', async () => {
    switchCommandJudge.mockResolvedValue({ kind: 'switched' });
    render(commandCard(failure), host);
    const row = host.querySelector('.judge-fail-notice-actions')!;
    const buttons = [...row.querySelectorAll('button')];
    expect(buttons.map(b => b.textContent)).toEqual(['Change judge model', 'Switch judge to gemini-4-carbon (Anthropic (direct))']);
    expect(buttons[0].classList.contains('action-btn-secondary')).toBe(true);
    expect(buttons[1].hasAttribute('data-not-choice')).toBe(true);
    await act(async () => buttons[1].click());
    expect(switchCommandJudge).toHaveBeenCalledWith({ model: 'gemini-4-carbon', provider: 'anthropic' });
    expect(host.querySelector('.permission-body-answered')).toBeNull();
  });

  it('shows a refreshed offer after a stale answer', async () => {
    switchCommandJudge.mockResolvedValue({ kind: 'stale', offer: { model: 'gpt-6-mini', provider: 'openai' } });
    render(commandCard(failure), host);
    await act(async () => switchButton()!.click());
    expect(switchButton()?.textContent).toBe('Switch judge to gpt-6-mini (OpenAI)');
  });

  it('hides once a stale answer offers nothing', async () => {
    switchCommandJudge.mockResolvedValue({ kind: 'stale', offer: null });
    render(commandCard(failure), host);
    await act(async () => switchButton()!.click());
    expect(switchButton()).toBeNull();
    const change = host.querySelector<HTMLButtonElement>('.judge-fail-notice-actions button')!;
    expect(change.classList.contains('action-btn-secondary')).toBe(false);
  });

  it('is absent on an answered card and without a suggestion', () => {
    render(commandCard(failure, { allowed: true }), host);
    expect(switchButton()).toBeNull();
    render(null, host);
    render(commandCard({ reason: 'The command judge timed out.', permanent: false }), host);
    expect(switchButton()).toBeNull();
  });
});

describe('the judge-failure notice on a coding-agent card', () => {
  it('replaces the auto-answer link', () => {
    render(
      <PermissionBody
        event={{ request_id: 'r-2', tool_use_id: 't-2', tool_name: 'Bash', input: {}, summary: 'x', judge_failure: failure }}
      />,
      host,
    );
    expect(host.querySelector('.permission-text + .judge-fail-notice')).not.toBeNull();
    expect(switchButton()).not.toBeNull();
    expect(host.querySelector('.permission-settings-link')).toBeNull();
  });
});
