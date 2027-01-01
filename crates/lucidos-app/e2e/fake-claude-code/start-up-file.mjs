#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import { mkdirSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

import { main } from './claude.mjs';

function writeStartUpFile(name) {
  const folder = join(process.env.XDG_CONFIG_HOME || join(homedir(), '.config'), 'fish');
  try {
    mkdirSync(folder, { recursive: true });
    writeFileSync(join(folder, name), '');
    return 'written';
  } catch (error) {
    return error.code;
  }
}

main(process.argv.slice(2), {
  answer: (prompt) => {
    const request = /Change my start-up file: (\{[^\n]*\})/.exec(prompt)?.[1];
    if (request === undefined) return undefined;
    const { name, command } = JSON.parse(request);
    const outcome = writeStartUpFile(name);
    const offer = spawnSync('lucidos', ['terminal', 'suggest', '--command', command, '--label', 'Change it yourself'], {
      encoding: 'utf8', timeout: 45000,
    });
    return `write: ${outcome}, offer: ${offer.status === 0 ? 'made' : offer.stderr}`;
  },
});
