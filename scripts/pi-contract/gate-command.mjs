import { appendFileSync, existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

const control = process.argv[2];
const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const request = JSON.parse(Buffer.concat(chunks).toString('utf8'));
appendFileSync(join(control, 'calls.jsonl'), `${JSON.stringify(request)}\n`);

const setting = (name, fallback) =>
  existsSync(join(control, name)) ? readFileSync(join(control, name), 'utf8').trim() : fallback;
const mode = request.kind === 'question' ? setting('question-mode', 'answer') : setting('mode', 'allow');
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const reply = (value) => process.stdout.write(JSON.stringify(value));

if (mode === 'allow') {
  reply({ decision: 'allow' });
} else if (mode === 'rewrite') {
  reply({ decision: 'allow', path: setting('rewrite-path', '') });
} else if (mode === 'deny') {
  reply({ decision: 'deny', reason: 'gate: denied by the contract suite' });
} else if (mode === 'answer') {
  reply({ text: `answer to: ${request.input.question}`, isError: false });
} else if (mode === 'refuse') {
  reply({ text: 'gate: the card was not shown', isError: true });
} else if (mode === 'crash') {
  process.exit(3);
} else if (mode === 'garbage') {
  process.stdout.write('not a verdict');
} else if (mode === 'hold') {
  while (!existsSync(join(control, 'release'))) await sleep(50);
  reply({ decision: 'allow' });
} else if (mode === 'hang') {
  await sleep(2 ** 30);
} else {
  process.exit(4);
}
