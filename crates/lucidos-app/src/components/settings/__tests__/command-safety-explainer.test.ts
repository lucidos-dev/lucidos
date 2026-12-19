import { describe, it, expect } from 'vitest';
// @ts-expect-error Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error same
import { dirname, resolve } from 'node:path';
// @ts-expect-error same
import { fileURLToPath } from 'node:url';

const here: string = dirname(fileURLToPath(import.meta.url));
const settingsView: string = readFileSync(resolve(here, '../SettingsView.tsx'), 'utf-8');

describe('Settings → Permissions: the Command safety explainer', () => {
  const section = settingsView.indexOf('data-search-anchor="command-safety"');
  const body = settingsView.slice(section, section + 2600).replace(/\s+/g, ' ');

  it('is on the page at all', () => {
    expect(section).toBeGreaterThan(-1);
  });

  it('explains from the section title, like the two allowlists under it', () => {
    expect(body).toMatch(
      /data-search-anchor="command-safety"> Command safety <Explainer title="Command safety">/,
    );
  });

  it('names the agent the guard covers, and both its channels', () => {
    expect(body).toMatch(/Lucidos Agent's<\/strong> own shell and Python tools/);
    expect(body).toMatch(/in chat and in triggers/);
  });

  it('says a trigger is never asked, and what decides for it instead', () => {
    expect(body).toMatch(/In chat a risky one asks you first/);
    expect(body).toMatch(/A trigger has nobody to ask/);
    expect(body).toMatch(/side-effect grant it declared/);
  });

  it('directs all four coding agents to the separate auto-answer switch', () => {
    expect(body).toContain('The Command guard switch applies only to the Lucidos Agent');
    expect(body).toContain('command cards from Claude Code, Codex, Pi, and Copilot');
    expect(body).toContain('Auto-answer coding-agent cards under Coding agent permissions');
  });

  it('says the judge answers a coding agent only under auto-answer', () => {
    expect(body).toMatch(/It answers a coding agent only under auto-answer/);
    expect(body).not.toMatch(/Turn the guard off and those ask you instead/);
  });

});

describe('Settings → Permissions: the Auto-answer coding-agent cards explainer', () => {
  const row = settingsView.indexOf('data-search-anchor="permissions:coding-agent-auto-answer"');
  const body = settingsView.slice(row, row + 2200).replace(/\s+/g, ' ');

  it('explains from the row label', () => {
    expect(body).toMatch(/Auto-answer coding-agent cards <Explainer title="Auto-answer coding-agent cards">/);
  });

  it('sits in the Coding agent permissions section', () => {
    expect(settingsView).toMatch(/lead=\{\(\s*<>\s*\{codingAgentAutoAnswerRow\(\)\}/);
    expect(body).toContain('The Command guard switch does not change this');
  });

  it('says what the switch widens, and what it costs', () => {
    expect(body).toContain('When Claude Code, Codex, Pi, or Copilot sends a command permission request');
    expect(body).toContain('static checks and the LLM judge to approve safe or reversible commands');
    expect(body).toContain('It does not create an undo checkpoint first');
    expect(body).toContain('Lucidos asks before allowing an irreversible request it has not already cleared');
  });

  it('distinguishes the allowlist and safe-request exceptions from auto-answer', () => {
    expect(body).toContain('With auto-answer off, Lucidos still honors the allowlist below');
    expect(body).toContain('approve requests from Codex, Pi, and Copilot that its static checks deem safe');
    expect(body).toContain('Other requests that need your decision reach you as cards');
  });

  it('says the catastrophic floor holds whatever the switches say', () => {
    expect(body).toMatch(/refuses recognized catastrophic requests, .+ regardless of these switches/);
  });
});

describe('Settings → Permissions: the Coding agent permissions allowlist description', () => {
  const editor = settingsView.indexOf('anchor="permissions:coding-agent"');
  const body = settingsView.slice(editor, editor + 1200).replace(/\s+/g, ' ');

  it('states live per-request checking and the Claude Code launch-time removal caveat', () => {
    expect(body).toContain('Lucidos checks this allowlist on each permission request from Claude Code, Codex, Pi, and Copilot');
    expect(body).toContain('Removing a non-command entry takes effect only in new Claude Code sessions, since running ones keep the entries loaded at launch');
  });
});
