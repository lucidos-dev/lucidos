#!/usr/bin/env node

import { spawnSync } from 'node:child_process';

import { main } from './claude.mjs';

const TOOL_USE_ID = 'toolu_fake_docker';

function run(program, args, input) {
  const done = spawnSync(program, args, { encoding: 'utf8', timeout: 120000, input });
  return done.stdout || done.stderr || String(done.error);
}

function useDocker() {
  const socket = (process.env.DOCKER_HOST ?? '').replace('unix://', '');
  return run('curl', ['--silent', '--show-error', '--max-time', '20', '--unix-socket', socket, 'http://docker/_ping']);
}

main(process.argv.slice(2), {
  answer: (prompt, sessionId) => {
    const request = /(Use|Ask for) Docker \S+$/.exec(prompt.trimEnd())?.[1];
    if (request === undefined) return undefined;
    const first = useDocker();
    if (request === 'Use') return `docker: ${first}`;
    const asked = run('lucidos', ['ask-permission', 'use-docker', '--reason', 'Run the test database.']);
    const id = /permission-request:[0-9a-f-]{36}/.exec(asked)?.[0];
    if (id === undefined) return `no request: ${asked}`;
    const input = { questions: [{ question: id, options: [{ label: 'Yes' }, { label: 'No' }] }] };
    return {
      toolUse: { type: 'tool_use', id: TOOL_USE_ID, name: 'AskUserQuestion', input },
      run: async () => {
        const payload = { session_id: sessionId, tool_use_id: TOOL_USE_ID, tool_input: input };
        const answered = run('lucidos', ['ask-user-question-hook'], JSON.stringify(payload));
        return {
          text: `before: ${first}\n\nanswered: ${answered}\n\nafter: ${useDocker()}`,
          result: { type: 'tool_result', tool_use_id: TOOL_USE_ID, content: 'answered', is_error: false },
        };
      },
    };
  },
});
