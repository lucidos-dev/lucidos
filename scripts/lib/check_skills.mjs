import { lstatSync, readdirSync, readlinkSync } from 'node:fs';
import { join } from 'node:path';
import { readAgentFrontmatter } from './agent_frontmatter.mjs';

const root = process.argv[2];
let failures = 0;
function report(path, message) {
  console.error(`${path}: ${message}`);
  failures++;
}

function check(path, validate) {
  try {
    validate(join(root, path));
  } catch (error) {
    report(path, error.message);
  }
}

if (readdirSync(root).includes('CLAUDE.md')) {
  report('CLAUDE.md', 'CLAUDE.md must not exist; keep the working agreement in AGENTS.md');
}

for (const kind of ['skills', 'rules', 'commands']) {
  const target = `.agents/${kind}`;
  check(target, (path) => {
    if (!lstatSync(path).isDirectory()) throw new Error('must be a real directory');
  });
  check(`.claude/${kind}`, (path) => {
    const expected = `../${target}`;
    if (!lstatSync(path).isSymbolicLink() || readlinkSync(path) !== expected) {
      throw new Error(`must link to ${expected}`);
    }
  });
}

function validateSkill(path, name) {
  if (!lstatSync(path).isFile()) throw new Error('SKILL.md must be a regular file');
  const doc = readAgentFrontmatter(path);
  if (doc.get('name') !== name) throw new Error(`name must match its directory (${name})`);
  const description = doc.get('description');
  if (typeof description !== 'string' || description.trim() === '') {
    throw new Error('description must be a non-empty string');
  }
  if ([...description].length > 1024) throw new Error('description exceeds 1024 characters');
}

let count = 0;
check('.agents/skills', (path) => {
  for (const entry of readdirSync(path, { withFileTypes: true })) {
    if (entry.name.startsWith('.') || (!entry.isDirectory() && !entry.isSymbolicLink())) continue;
    if (entry.isSymbolicLink()) {
      report(`.agents/skills/${entry.name}`, 'canonical skill must be a real directory');
      continue;
    }
    count++;
    check(`.agents/skills/${entry.name}/SKILL.md`, (file) => validateSkill(file, entry.name));
  }
  if (count === 0) throw new Error('no skills found');
});

if (failures) process.exitCode = 1;
else console.log(`Validated ${count} Agent Skills and all Claude Code adapters.`);
