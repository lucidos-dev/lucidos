#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const fake = fileURLToPath(new URL('./pi.mjs', import.meta.url));
const suite = fileURLToPath(new URL('../../../../scripts/pi-contract/contract.test.mjs', import.meta.url));
const cases = [
  'the gate proves itself before the first command is answered',
  'no extension means no proof',
  'the RPC bash command runs no shell',
  'the Gemini 4 ids resolve offline with the reasoning levels Lucidos lists',
];

const run = spawnSync(process.execPath, ['--test', '--test-reporter=tap', '--test-concurrency=1',
  '--test-name-pattern', `^(?:${cases.join('|')})$`, suite], {
  env: { ...process.env, PI_CONTRACT_BIN: fake }, stdio: 'inherit',
});
if (run.error) throw run.error;
process.exitCode = run.status ?? 1;
