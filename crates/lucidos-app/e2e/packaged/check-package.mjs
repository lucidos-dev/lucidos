import { mkdir, mkdtemp, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { DisposableService, freePort } from './service.mjs';
import { PROJECTS, checkUsableUi, openContext, refusedResponses } from './usable-ui.mjs';

const LEGS = [
  ['desktop-chromium', 'pair-desktop'],
  ['phone-chromium', 'pair-phone'],
  ['phone-webkit', 'pair-phone'],
];

const args = Object.fromEntries(process.argv.slice(2).map(arg => arg.replace(/^--/, '').split('=')));
if (!args.app || !args.out) throw new Error('usage: check-package.mjs --app=<bundle executable> --out=<dir>');
await mkdir(args.out, { recursive: true });
const parent = await mkdtemp('/tmp/lucidos-ui.');
const service = new DisposableService({
  appBin: args.app, scope: join(parent, 'run'), port: await freePort(), log: join(args.out, 'service.log'),
}).start();
const report = { app: args.app, scope: service.scope, legs: [] };
try {
  report.healthyMs = await service.waitHealthy();
  for (const [project, expect] of LEGS) {
    const browser = await PROJECTS[project].engine.launch({ headless: true });
    try {
      const { context, traffic } = await openContext(browser, project, service.origin);
      const page = await context.newPage();
      const leg = await checkUsableUi(page, { origin: service.origin, expect });
      for (const r of refusedResponses(traffic)) leg.failures.push(`${r.type} ${r.method} ${r.path} answered ${r.status}`);
      leg.ok = leg.failures.length === 0;
      leg.offOrigin = traffic.offOrigin;
      leg.screenshot = join(args.out, `${project}.png`);
      await page.screenshot({ path: leg.screenshot });
      report.legs.push({ project, expect, ...leg });
    } finally {
      await browser.close();
    }
  }
} finally {
  report.stopMs = await service.stop();
  report.ok = report.legs.length === LEGS.length && report.legs.every(leg => leg.ok);
  await writeFile(join(args.out, 'usable-ui.json'), JSON.stringify(report, null, 2));
}
for (const leg of report.legs) {
  console.log(`${leg.ok ? 'PASS' : 'FAIL'} ${leg.project} ${leg.expect}: document ${leg.documentMs} ms, ready ${leg.readyMs ?? '-'} ms`);
  for (const failure of new Set(leg.failures)) console.log(`  ${failure}`);
}
process.exitCode = report.ok ? 0 : 1;
