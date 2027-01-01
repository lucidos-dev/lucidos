import { readFileSync } from 'node:fs';

const { isMap, parseDocument } = await import('yaml').catch((error) => {
  throw new Error('Cannot load the locked YAML parser. Provision the repository development dependencies.', { cause: error });
});

export function readAgentFrontmatter(path) {
  const lines = new TextDecoder('utf-8', { fatal: true }).decode(readFileSync(path)).split(/\r?\n/);
  if (lines[0] !== '---') throw new Error('missing opening frontmatter fence');
  const end = lines.indexOf('---', 1);
  if (end < 0) throw new Error('missing closing frontmatter fence');
  const doc = parseDocument(lines.slice(1, end).join('\n'), { strict: true, uniqueKeys: true, version: '1.2' });
  const problem = doc.errors[0] ?? doc.warnings[0];
  if (problem) throw new Error(`invalid YAML: ${problem.message}`);
  if (!isMap(doc.contents)) throw new Error('frontmatter must be a YAML mapping');
  return doc;
}
