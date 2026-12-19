import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import picomatch from 'picomatch';
import { readAgentFrontmatter } from './agent_frontmatter.mjs';

const [, , root, ...args] = process.argv;
const paths = args.map((arg) => arg.replace(/^\.\//, ''));
for (const path of paths) {
  if (path.split('/').some((part) => part === '' || part === '.' || part === '..')) {
    console.error(`Expected a repo-relative file path, got ${JSON.stringify(path)}`);
    process.exitCode = 1;
  }
}

if (!process.exitCode) {
  const rules = readFileSync(0, 'utf8').split('\n').filter(Boolean);
  for (const rule of rules) {
    try {
      const patterns = readAgentFrontmatter(join(root, rule)).get('paths', true)?.items;
      if (!patterns?.length || !patterns.every((pattern) => typeof pattern.value === 'string')) {
        throw new Error('paths must contain a list of glob strings');
      }
      const matches = picomatch(patterns.map((pattern) => pattern.value), { dot: true, nonegate: true, noext: true });
      if (paths.some((path) => matches(path))) console.log(rule);
    } catch (error) {
      console.error(`${rule}: ${error.message}`);
      process.exitCode = 1;
    }
  }
}
