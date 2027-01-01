import { readFileSync, renameSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { firstErrorLine } from '../../crates/lucidos-app/dev-build-watch.mjs';

const [store, commit, state, buildId, stage, log] = process.argv.slice(2);
const failed = state === 'failed';
const record = {
  commit,
  state,
  build_id: buildId,
  at: new Date().toISOString(),
  stage: failed ? stage : null,
  error: failed ? firstErrorLine(readFileSync(log, 'utf8')) : null,
};
const file = join(store, 'frontend-build.json');
const staged = `${file}.${process.pid}.tmp`;
writeFileSync(staged, `${JSON.stringify(record, null, 2)}\n`);
renameSync(staged, file);
