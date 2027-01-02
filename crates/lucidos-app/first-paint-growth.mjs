#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export const FIRST_PAINT_REPORT_FILE = 'first-paint-report.json';

const RULER = fileURLToPath(new URL('./vite/chunkBudget.ts', import.meta.url));

export const GROWTH_THRESHOLD_BYTES = 2000;

export const GROWTH_TRAILER = 'First-paint-growth';

export const ARCHIVE_PATHS = ['crates/lucidos-app', 'packages', 'package.json', 'package-lock.json', 'system-widgets'];

const NPM_CONFIG = '.npmrc';

const APP_DIR = 'crates/lucidos-app';


export function signedKb(bytes) {
  return `${bytes < 0 ? '-' : '+'}${(Math.abs(bytes) / 1000).toFixed(2)} kB`;
}

function kb(bytes) {
  return `${(bytes / 1000).toFixed(2)} kB`;
}

export function isFirstPaintInput(path) {
  if (/(^|\/)__tests__\//.test(path) || /\.(test|spec)\.[cm]?[jt]sx?$/.test(path)) return false;
  if (path.startsWith(`${APP_DIR}/e2e/`) || /(\.rs|(^|\/)Cargo\.toml)$/.test(path)) return false;
  return ARCHIVE_PATHS.some((root) => path === root || path.startsWith(`${root}/`));
}

export function parseReport(text) {
  try {
    const { firstPaint, entry } = JSON.parse(text);
    if (!firstPaint || !Number.isFinite(firstPaint.bytes) || !Number.isFinite(firstPaint.gzipBytes)) return null;
    return {
      entryBytes: entry?.bytes ?? 0,
      setBytes: firstPaint.bytes,
      setGzipBytes: firstPaint.gzipBytes,
      budgetBytes: firstPaint.budgetBytes,
      chunks: firstPaint.chunks ?? [],
    };
  } catch {
    return null;
  }
}

export function parseReasons(output) {
  return output.split('\n').map((line) => line.trim()).filter(Boolean);
}

function growthLine(base, head) {
  const delta = head.setBytes - base.setBytes;
  const gzip = head.setGzipBytes - base.setGzipBytes;
  return `${signedKb(delta)} raw (${signedKb(gzip)} gzip), from ${kb(base.setBytes)} to ${kb(head.setBytes)}`;
}

export function growthVerdict(base, head, reasons) {
  const deltaBytes = head.setBytes - base.setBytes;
  const deltaGzipBytes = head.setGzipBytes - base.setGzipBytes;
  const line = `First-paint growth: ${growthLine(base, head)}.`;
  const threshold = kb(GROWTH_THRESHOLD_BYTES);
  if (deltaBytes < 0) return { kind: 'shrink', deltaBytes, deltaGzipBytes, message: `${line} A shrink.` };
  if (deltaBytes <= GROWTH_THRESHOLD_BYTES) {
    return { kind: 'within', deltaBytes, deltaGzipBytes, message: `${line} Within the ${threshold} threshold.` };
  }
  if (reasons.length > 0) {
    const stated = reasons.map((r) => `  - ${r}`).join('\n');
    return {
      kind: 'reasoned', deltaBytes, deltaGzipBytes,
      message: `${line} Over the ${threshold} threshold, with this reason:\n${stated}`,
    };
  }
  return {
    kind: 'fail', deltaBytes, deltaGzipBytes,
    message: `${line} Over the ${threshold} threshold, with no reason given.\n`
      + 'Move code the first frame does not draw behind a dynamic import, or say why\n'
      + 'the first frame needs it, in a trailer on a commit of this change:\n\n'
      + `  ${GROWTH_TRAILER}: <why a cold open must load it>\n\nSee ADR 0454.`,
  };
}

export function changesFromReflog(output) {
  const tips = output.split('\n').map((l) => l.trim()).filter(Boolean).reverse();
  const changes = [];
  for (let i = 1; i < tips.length; i += 1) {
    if (tips[i] !== tips[i - 1]) changes.push({ from: tips[i - 1], to: tips[i] });
  }
  return changes;
}

const TOP_ADDERS = 5;
const TOP_SHRINKS = 3;

function changeLine(c) {
  let why = '';
  if (c.reasons.length > 0) why = `: ${c.reasons.join(' / ')}`;
  else if (c.deltaBytes > GROWTH_THRESHOLD_BYTES) why = ': no reason given';
  return `- ${signedKb(c.deltaBytes)} raw (${signedKb(c.deltaGzipBytes)} gzip) ${c.subject}${why}`;
}

export function formatReport({ since, latest, changes, top = TOP_ADDERS }) {
  if (changes.length === 0) return `First-paint growth: no change to main touched the first-paint set in the ${since}.`;
  const net = changes.reduce((sum, c) => sum + c.deltaBytes, 0);
  const netGzip = changes.reduce((sum, c) => sum + c.deltaGzipBytes, 0);
  const adders = changes.filter((c) => c.deltaBytes > 0).sort((a, b) => b.deltaBytes - a.deltaBytes).slice(0, top);
  const shrinks = changes.filter((c) => c.deltaBytes < 0).sort((a, b) => a.deltaBytes - b.deltaBytes).slice(0, TOP_SHRINKS);
  const lines = [
    `First-paint growth, ${since}: ${signedKb(net)} raw (${signedKb(netGzip)} gzip) net over ${changes.length} changes.`
      + (latest ? ` The set is ${kb(latest.setBytes)}, budget ${kb(latest.budgetBytes)}.` : ''),
  ];
  if (adders.length > 0) lines.push('Biggest adders:', ...adders.map(changeLine));
  if (shrinks.length > 0) lines.push('Shrinks:', ...shrinks.map(changeLine));
  return lines.join('\n');
}


function git(repoRoot, args) {
  const out = spawnSync('git', args, { cwd: repoRoot, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
  return { ok: out.status === 0, stdout: (out.stdout ?? '').trim() };
}

export function resolveMergeBase(repoRoot, baseRef) {
  const out = git(repoRoot, ['merge-base', baseRef, 'HEAD']);
  return out.ok && out.stdout ? out.stdout : null;
}

function measureKey(repoRoot) {
  const hash = createHash('sha256');
  for (const path of [join(repoRoot, 'package-lock.json'), RULER, join(dirname(RULER), 'shellChunk.ts')]) {
    hash.update(existsSync(path) ? readFileSync(path) : 'missing');
  }
  return hash.digest('hex').slice(0, 12);
}

export function rulerConfigSource(appConfig, ruler = RULER, historical = false) {
  return [
    `import base from ${JSON.stringify(appConfig)};`,
    `import { CHUNK_BUDGET_PLUGIN, chunkBudget } from ${JSON.stringify(ruler)};`,
    'export default async (env) => {',
    "  const config = typeof base === 'function' ? await base(env) : base;",
    ...(historical ? [
      '  const plugins = (config.plugins ?? []).flat(Infinity).filter((p) => p?.name !== CHUNK_BUDGET_PLUGIN);',
      '  return { ...config, plugins: [...plugins, chunkBudget(true, true)] };',
    ] : [
      '  return { ...config, plugins: [...(config.plugins ?? []), chunkBudget(false, true)] };',
    ]),
    '};',
    '',
  ].join('\n');
}

export function viteBuild({ appDir, outDir, historical = false }) {
  const appConfig = join(appDir, 'vite.config.ts');
  if (!existsSync(appConfig)) throw new Error(`no vite.config.ts in ${appDir}`);
  const vitePackage = createRequire(join(appDir, 'package.json')).resolve('vite/package.json');
  const configDir = mkdtempSync(join(tmpdir(), 'first-paint-config-'));
  try {
    symlinkSync(dirname(dirname(vitePackage)), join(configDir, 'node_modules'));
    const wrapper = join(configDir, 'first-paint.config.mjs');
    writeFileSync(wrapper, rulerConfigSource(appConfig, RULER, historical));
    const env = { ...process.env };
    delete env.LUCIDOS_ATOMIC_DIST;
    delete env.LUCIDOS_DEV_BUILD_WATCH;
    const bin = resolve(dirname(vitePackage), 'bin/vite.js');
    const out = spawnSync(process.execPath, [bin, 'build', '--config', wrapper, '--outDir', outDir, '--emptyOutDir'], {
      cwd: appDir, env, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024,
    });
    if (out.status !== 0) {
      const tail = `${out.stdout ?? ''}\n${out.stderr ?? ''}`.trim().split('\n').slice(-12).join('\n');
      throw new Error(`vite build exited ${out.status}:\n${tail}`);
    }
  } finally {
    rmSync(configDir, { recursive: true, force: true });
  }
}

function measureInto(appDir, build, historical = false) {
  const outDir = mkdtempSync(join(tmpdir(), 'first-paint-out-'));
  try {
    build({ appDir, outDir, historical, reportPath: join(outDir, FIRST_PAINT_REPORT_FILE) });
    const path = join(outDir, FIRST_PAINT_REPORT_FILE);
    return existsSync(path) ? parseReport(readFileSync(path, 'utf8')) : null;
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
}

export function prepareGenerated({ repoRoot, sha, tree, exact = false }) {
  const codegen = join(repoRoot, 'scripts/codegen.sh');
  if (existsSync(codegen)) {
    for (const step of ['wire', 'engine']) {
      const cacheDir = (...rev) => spawnSync('bash', [codegen, '--cache-dir', '--step', step, ...rev], { cwd: repoRoot, encoding: 'utf8' });
      let found = cacheDir(sha);
      if (found.status !== 0 && exact) throw new Error(`no ${step} rendering of ${sha.slice(0, 7)} in the codegen cache.`);
      if (found.status !== 0) found = cacheDir();
      if (found.status !== 0) throw new Error(`no ${step} rendering of ${sha.slice(0, 7)} or of this tree in the codegen cache. Run: ./scripts/codegen.sh`);
      const cache = found.stdout.trim();
      const internal = join(cache, '.codegen');
      cpSync(cache, tree, { recursive: true, force: false, filter: (src) => src !== internal });
    }
  }
  const sdk = join(tree, 'packages/lucidos-sdk');
  if (!existsSync(join(sdk, 'build.mjs'))) return;
  const out = spawnSync(process.execPath, ['build.mjs'], { cwd: sdk, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
  if (out.status !== 0) {
    const tail = `${out.stdout ?? ''}\n${out.stderr ?? ''}`.trim().split('\n').slice(-12).join('\n');
    throw new Error(`the SDK build exited ${out.status}:\n${tail}`);
  }
}

function runNpm(cwd, args, env) {
  const out = spawnSync('npm', args, { cwd, env, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
  if (out.status !== 0) {
    const tail = `${out.stdout ?? ''}\n${out.stderr ?? ''}`.trim().split('\n').slice(-12).join('\n');
    throw new Error(`npm ${args[0]} exited ${out.status}:\n${tail}`);
  }
  return (out.stdout ?? '').trim();
}

export function treeNpm(tree, args, env = process.env) {
  const cache = runNpm(tree, ['config', 'get', 'cache'], env);
  const configDir = mkdtempSync(join(tmpdir(), 'first-paint-npmrc-'));
  try {
    const userconfig = join(configDir, 'user.npmrc');
    const globalconfig = join(configDir, 'global.npmrc');
    writeFileSync(userconfig, '');
    writeFileSync(globalconfig, '');
    const repoOnly = Object.fromEntries(Object.entries(env).filter(([key]) => !/^npm_config_/i.test(key)));
    return runNpm(tree, [...args, '--userconfig', userconfig, '--globalconfig', globalconfig, '--cache', cache], repoOnly);
  } finally {
    rmSync(configDir, { recursive: true, force: true });
  }
}

export function npmCi(tree, env = process.env) {
  treeNpm(tree, ['ci', '--ignore-scripts', '--prefer-offline', '--no-audit', '--no-fund'], env);
  if (existsSync(join(tree, 'node_modules/esbuild'))) treeNpm(tree, ['rebuild', 'esbuild'], env);
}

function readBytes(path) {
  return existsSync(path) ? readFileSync(path) : null;
}

export function measureWorktree(repoRoot, build = viteBuild) {
  return measureInto(join(repoRoot, APP_DIR), build);
}

export function measureCommit({ repoRoot, sha, cacheDir, build = viteBuild, install = npmCi }) {
  const cached = join(cacheDir, `${sha}-${measureKey(repoRoot)}.json`);
  if (existsSync(cached)) {
    const report = parseReport(readFileSync(cached, 'utf8'));
    if (report) return { report };
  }
  const noReport = {
    error: `${sha.slice(0, 7)} wrote no first-paint report: its tree has no app to build.`,
  };
  const paths = [...ARCHIVE_PATHS, NPM_CONFIG].filter((p) => git(repoRoot, ['cat-file', '-e', `${sha}:${p}`]).ok);
  if (!paths.includes(APP_DIR)) return noReport;
  const tree = mkdtempSync(join(tmpdir(), 'first-paint-tree-'));
  try {
    const archive = spawnSync('git', ['archive', '--format=tar', sha, ...paths], { cwd: repoRoot, maxBuffer: 1024 * 1024 * 1024 });
    if (archive.status !== 0) return { error: `git archive of ${sha.slice(0, 7)} failed.` };
    const untar = spawnSync('tar', ['-x', '-C', tree], { input: archive.stdout });
    if (untar.status !== 0) return { error: `extracting ${sha.slice(0, 7)} failed.` };
    const ownLock = readBytes(join(tree, 'package-lock.json'));
    const repoLock = readBytes(join(repoRoot, 'package-lock.json'));
    if (ownLock && !(repoLock && ownLock.equals(repoLock))) {
      if (!existsSync(join(tree, NPM_CONFIG)) && existsSync(join(repoRoot, NPM_CONFIG))) {
        copyFileSync(join(repoRoot, NPM_CONFIG), join(tree, NPM_CONFIG));
      }
      try {
        install(tree);
      } catch (err) {
        return { error: `installing the dependencies of ${sha.slice(0, 7)} failed: ${err.message}` };
      }
    } else if (existsSync(join(repoRoot, 'node_modules'))) {
      symlinkSync(join(repoRoot, 'node_modules'), join(tree, 'node_modules'));
    }
    try {
      prepareGenerated({ repoRoot, sha, tree });
    } catch (err) {
      return { error: `preparing the generated files of ${sha.slice(0, 7)} failed: ${err.message}` };
    }
    let report;
    try {
      report = measureInto(join(tree, APP_DIR), build, true);
    } catch (err) {
      return { error: `the build of ${sha.slice(0, 7)} failed: ${err.message}` };
    }
    if (!report) return noReport;
    mkdirSync(cacheDir, { recursive: true });
    writeFileSync(cached, JSON.stringify({
      version: 1,
      entry: { bytes: report.entryBytes },
      firstPaint: {
        bytes: report.setBytes, gzipBytes: report.setGzipBytes, budgetBytes: report.budgetBytes, chunks: report.chunks,
      },
    }));
    return { report };
  } finally {
    rmSync(tree, { recursive: true, force: true });
  }
}

function changedPaths(repoRoot, base) {
  const tracked = git(repoRoot, ['diff', '--name-only', base]).stdout;
  const untracked = git(repoRoot, ['ls-files', '--others', '--exclude-standard']).stdout;
  return `${tracked}\n${untracked}`.split('\n').filter(Boolean);
}

function reasonsSince(repoRoot, base) {
  return parseReasons(git(repoRoot, ['log', `--format=%(trailers:key=${GROWTH_TRAILER},valueonly)`, `${base}..HEAD`]).stdout);
}

const MERGE_MAIN = 'Please merge main and run again.';

export function runCheck({
  repoRoot, baseRef = 'main', cacheDir = join(repoRoot, '.lucidos/first-paint'), build = viteBuild, install = npmCi,
  measureHead = () => measureWorktree(repoRoot, build),
}) {
  const base = resolveMergeBase(repoRoot, baseRef);
  if (!base) {
    return { exitCode: 1, text: `First-paint growth: no merge base with ${baseRef}, so no baseline. ${MERGE_MAIN}` };
  }
  if (!changedPaths(repoRoot, base).some(isFirstPaintInput)) {
    return { exitCode: 0, text: `First-paint growth: no first-paint input changed since the merge base ${base.slice(0, 7)}.` };
  }
  const measured = measureCommit({ repoRoot, sha: base, cacheDir, build, install });
  if (measured.error) {
    return { exitCode: 1, text: `First-paint growth: no baseline. The merge base ${measured.error} ${MERGE_MAIN}` };
  }
  let head;
  try {
    head = measureHead();
  } catch (err) {
    return { exitCode: 1, text: `First-paint growth: this tree's build failed.\n${err.message}` };
  }
  if (!head) return { exitCode: 1, text: 'First-paint growth: this tree wrote no first-paint report.' };
  const verdict = growthVerdict(measured.report, head, reasonsSince(repoRoot, base));
  return {
    exitCode: verdict.kind === 'fail' ? 1 : 0,
    text: `Against the merge base ${base.slice(0, 7)} with ${baseRef}.\n${verdict.message}`,
  };
}

const CODEGEN_LIB = 'scripts/lib/codegen.sh';

export const LANDING_CHECK_SCRATCH_ENV = 'LUCIDOS_LANDING_CHECK_SCRATCH';

function must(out, what) {
  if (!out.ok) throw new Error(`${what} failed`);
  return out.stdout;
}

export function codegenFingerprinter({ repoRoot, candidate, scratch }) {
  if (!must(git(repoRoot, ['ls-tree', candidate, '--', CODEGEN_LIB]), `reading ${candidate.slice(0, 7)}`)) {
    return () => 'no codegen';
  }
  const lib = join(scratch, 'codegen-lib.sh');
  const blob = spawnSync('git', ['show', `${candidate}:${CODEGEN_LIB}`], { cwd: repoRoot, maxBuffer: 64 * 1024 * 1024 });
  if (blob.status !== 0) throw new Error(`reading ${CODEGEN_LIB} from ${candidate.slice(0, 7)} failed`);
  writeFileSync(lib, blob.stdout);
  return (rev) => {
    const out = spawnSync('bash', ['-c', 'set -o pipefail && source "$1" && codegen_fingerprint "$2" "$3"', 'fingerprint', lib, repoRoot, rev], {
      encoding: 'utf8',
    });
    if (out.status !== 0) throw new Error(`the codegen fingerprint of ${rev.slice(0, 7)} failed: ${(out.stderr ?? '').trim()}`);
    return out.stdout.trim();
  };
}

export function landingVerdict({ sides, candidate, changedPaths, fingerprint, buildCandidate }) {
  const candidatePrint = fingerprint(candidate);
  for (const side of sides) {
    if (!changedPaths(side.sha, candidate).some(isFirstPaintInput) && fingerprint(side.sha) === candidatePrint) {
      return {
        exitCode: 0,
        text: `Landing check: the frontend build inputs match the ${side.name} commit ${side.sha.slice(0, 7)}, so nothing to build.`,
      };
    }
  }
  try {
    buildCandidate();
  } catch (err) {
    return { exitCode: 1, text: `Landing check: the merged frontend build failed.\n${err.message}` };
  }
  return { exitCode: 0, text: 'Landing check: the merged frontend builds within its budgets.' };
}

export function ancestorNodeModules(dir) {
  for (let at = dirname(resolve(dir)); ; at = dirname(at)) {
    if (existsSync(join(at, 'node_modules'))) return join(at, 'node_modules');
    if (dirname(at) === at) return null;
  }
}

function buildInWorktree({ repoRoot, candidate, scratch }) {
  const tree = join(scratch, 'candidate');
  const leak = ancestorNodeModules(tree);
  if (leak) throw new Error(`${leak} sits above the scratch checkout, so the build could resolve packages the candidate does not declare.`);
  must(git(repoRoot, ['worktree', 'add', '--detach', tree, candidate]), `checking out ${candidate.slice(0, 7)}`);
  const out = spawnSync(process.execPath, [join(tree, APP_DIR, 'first-paint-growth.mjs'), 'landing-build', '--source', repoRoot], {
    cwd: tree, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024,
  });
  if (out.status !== 0) {
    throw new Error(`${out.stdout ?? ''}\n${out.stderr ?? ''}`.trim().split('\n').slice(-20).join('\n'));
  }
}

export function revisionChangedPaths(repoRoot, from, to) {
  const out = spawnSync('git', ['diff', '--name-only', '--no-renames', '-z', from, to], {
    cwd: repoRoot, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024,
  });
  if (out.status !== 0) throw new Error(`diffing ${from.slice(0, 7)} failed`);
  return out.stdout.split('\0').filter(Boolean);
}

export function runLanding({ repoRoot, mainSide, certified, candidate, scratch }) {
  try {
    if (!scratch) throw new Error(`${LANDING_CHECK_SCRATCH_ENV} is not set`);
    return landingVerdict({
      sides: [{ name: 'certified', sha: certified }, { name: 'main', sha: mainSide }],
      candidate,
      changedPaths: (from, to) => revisionChangedPaths(repoRoot, from, to),
      fingerprint: codegenFingerprinter({ repoRoot, candidate, scratch }),
      buildCandidate: () => buildInWorktree({ repoRoot, candidate, scratch }),
    });
  } catch (err) {
    return { exitCode: 1, text: `Landing check: could not check the merge.\n${err.message}` };
  }
}

export function runLandingBuild({
  tree, source, build = viteBuild, install = npmCi, render = () => prepareGenerated({ repoRoot: tree, sha: 'HEAD', tree, exact: true }),
}) {
  const ownLock = readBytes(join(tree, 'package-lock.json'));
  const sourceLock = readBytes(join(source, 'package-lock.json'));
  if (ownLock && !(sourceLock && ownLock.equals(sourceLock))) {
    install(tree);
  } else if (existsSync(join(source, 'node_modules')) && !existsSync(join(tree, 'node_modules'))) {
    symlinkSync(join(source, 'node_modules'), join(tree, 'node_modules'));
  }
  render();
  const report = measureWorktree(tree, build);
  if (!report) throw new Error('the merged tree wrote no first-paint report.');
  return { exitCode: 0, text: `First-paint set ${kb(report.setBytes)} of ${kb(report.budgetBytes)}.` };
}

function reflogTips(repoRoot, ref, hours) {
  const since = Date.now() / 1000 - hours * 3600;
  const out = git(repoRoot, ['reflog', 'show', '--date=unix', '--format=%H %gd', `refs/heads/${ref}`]).stdout;
  const tips = [];
  for (const line of out.split('\n')) {
    const [sha, selector] = line.split(' ');
    const at = Number(/@\{(\d+)\}/.exec(selector ?? '')?.[1]);
    if (!sha || !Number.isFinite(at)) continue;
    tips.push(sha);
    if (at < since) break;
  }
  return tips;
}

function changeSubject(repoRoot, from, to) {
  const subjects = git(repoRoot, ['log', '--no-merges', '--format=%s', `${from}..${to}`]).stdout.split('\n').filter(Boolean);
  return subjects.find((s) => /^(feat|fix|perf|refactor)(\(|:)/.test(s)) ?? subjects[0] ?? '(a merge with no commits of its own)';
}

export function runReport({
  repoRoot, ref = 'main', hours = 24, top = TOP_ADDERS, cacheDir = join(repoRoot, '.lucidos/first-paint'), build = viteBuild,
  install = npmCi,
}) {
  const tips = reflogTips(repoRoot, ref, hours);
  if (tips.length === 0) return { exitCode: 0, text: `First-paint growth: ${ref} has no reflog here, so no ranking.` };
  const changes = [];
  const failures = [];
  for (const { from, to } of changesFromReflog(tips.join('\n'))) {
    const touched = git(repoRoot, ['diff', '--name-only', from, to]).stdout.split('\n').some(isFirstPaintInput);
    if (!touched) continue;
    const before = measureCommit({ repoRoot, sha: from, cacheDir, build, install });
    const after = measureCommit({ repoRoot, sha: to, cacheDir, build, install });
    if (before.error || after.error) {
      failures.push(`${changeSubject(repoRoot, from, to)}: ${before.error ?? after.error}`);
      continue;
    }
    changes.push({
      to,
      subject: changeSubject(repoRoot, from, to),
      deltaBytes: after.report.setBytes - before.report.setBytes,
      deltaGzipBytes: after.report.setGzipBytes - before.report.setGzipBytes,
      reasons: parseReasons(git(repoRoot, ['log', `--format=%(trailers:key=${GROWTH_TRAILER},valueonly)`, `${from}..${to}`]).stdout),
    });
  }
  const latest = measureCommit({ repoRoot, sha: tips[0], cacheDir, build, install }).report ?? null;
  const text = formatReport({ since: `last ${hours} hours`, latest, changes, top });
  const unmeasured = failures.length > 0 ? `\nNot measured:\n${failures.map((f) => `- ${f}`).join('\n')}` : '';
  return { exitCode: 0, text: text + unmeasured };
}


function option(args, name, fallback) {
  const at = args.indexOf(name);
  return at === -1 ? fallback : args[at + 1];
}

function main(argv) {
  const [command, ...args] = argv;
  const repoRoot = git(process.cwd(), ['rev-parse', '--show-toplevel']).stdout;
  let result;
  if (command === 'check') {
    result = runCheck({ repoRoot, baseRef: option(args, '--base', 'main') });
  } else if (command === 'landing') {
    result = runLanding({
      repoRoot,
      mainSide: option(args, '--main-side'),
      certified: option(args, '--certified'),
      candidate: option(args, '--candidate'),
      scratch: process.env[LANDING_CHECK_SCRATCH_ENV],
    });
  } else if (command === 'landing-build') {
    try {
      result = runLandingBuild({ tree: repoRoot, source: option(args, '--source') });
    } catch (err) {
      result = { exitCode: 1, text: err.message };
    }
  } else if (command === 'report') {
    result = runReport({ repoRoot, hours: Number(option(args, '--hours', '24')), top: Number(option(args, '--top', String(TOP_ADDERS))) });
  } else {
    result = {
      exitCode: 2,
      text: 'usage: first-paint-growth.mjs check [--base <ref>] | report [--hours <n>] [--top <n>]\n'
        + '       | landing --main-side <sha> --certified <sha> --candidate <sha> | landing-build --source <checkout>',
    };
  }
  console.log(result.text);
  process.exitCode = result.exitCode;
}

const invokedDirectly = process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url);
if (invokedDirectly) main(process.argv.slice(2));
