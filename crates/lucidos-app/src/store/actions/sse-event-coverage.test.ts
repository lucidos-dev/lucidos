import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';
import ts from 'typescript';

const here = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(here, '../../../../..');

const SYSTEM_EVENT_RS = 'crates/lucidos-events/src/engine/event_bus_system_event.rs';
const SSE_ROUTE_RS = 'crates/lucidos-core/src/core/event_subscription/frames.rs';

const DISPATCHERS = [
  { file: 'thread-sync.ts', fn: 'handleGlobalEvent' },
  { file: 'entityReferences.ts', fn: 'processSSEForReferences' },
];
const DISPATCHER_FILES = DISPATCHERS.map((d) => d.file).join(' or ');

const HISTORICAL_AGENT_INSTALL_EVENT =
  'Retained for historical events. CodingAgent install events drive Settings for all four agents.';

const HISTORICAL_MAIN_CHECK_EVENT =
  'Retained for historical queries and restore settlement. The Software Factory owns live check status.';

const NO_UI_STATE: Record<string, string> = {
  MainCheckStarted: HISTORICAL_MAIN_CHECK_EVENT,
  MainCheckRunLinked: HISTORICAL_MAIN_CHECK_EVENT,
  MainCheckPassed: HISTORICAL_MAIN_CHECK_EVENT,
  MainCheckFailed: HISTORICAL_MAIN_CHECK_EVENT,
  MainCheckAbandoned: HISTORICAL_MAIN_CHECK_EVENT,
  MainCheckSuperseded: HISTORICAL_MAIN_CHECK_EVENT,
  MainCheckRepairStarted: HISTORICAL_MAIN_CHECK_EVENT,
  MainCheckRedClosed: HISTORICAL_MAIN_CHECK_EVENT,
  PiInstallStarted: HISTORICAL_AGENT_INSTALL_EVENT,
  PiDownloadProgressed: HISTORICAL_AGENT_INSTALL_EVENT,
  PiInstalled: HISTORICAL_AGENT_INSTALL_EVENT,
  PiInstallFailed: HISTORICAL_AGENT_INSTALL_EVENT,
  PiRemoved: HISTORICAL_AGENT_INSTALL_EVENT,
  CopilotInstallStarted: HISTORICAL_AGENT_INSTALL_EVENT,
  CopilotDownloadProgressed: HISTORICAL_AGENT_INSTALL_EVENT,
  CopilotInstalled: HISTORICAL_AGENT_INSTALL_EVENT,
  CopilotInstallFailed: HISTORICAL_AGENT_INSTALL_EVENT,
  CopilotRemoved: HISTORICAL_AGENT_INSTALL_EVENT,
  ReviewVerdictRecorded:
    'A structured checkpoint for repository flows. The review response still drives the transcript.',
  HardenCertificateCarried:
    'The lander updates the lane certificate for a disjoint catch-up. The UI reads the lane snapshot in ChangesUpdated.',
  EngineBuildCompleted:
    'a durable rebuild result for event queries; EngineBuildStateChanged drives the live build state',
  EngineBootCompleted:
    'a durable boot timing report for event queries; the shell holds no timing state',
  StraySignalReceived:
    'a durable record of who sent a SIGTERM the engine ignored, for event queries; no UI shows it',
  FrontendBuildWatchNoticeAcknowledged:
    'the durable ack the tracker reads; FrontendBuildWatchStateChanged carries the hidden notice to every device',
  FrontendBuildWatchRestartRequested:
    'an audit record of who asked; FrontendBuildWatchStateChanged carries the restarting state to every device',
  EngineVersionActivated:
    'a boot record emitted before serving SSE; clients read the current version from the version status endpoint',
  ServedFrontendCommitChanged:
    'a durable record of the served commit; ServedFrontendAdvanced prompts the client to check for an update',
  LaneArrivalsHeld:
    'the lane snapshot names the hold, and rides the ChangesUpdated the lane sends beside it',
  LaneArrivalsReleased:
    'the lane snapshot drops the hold, and rides the ChangesUpdated the lane sends beside it',
  LaneBatchBaseVerified:
    'The lane records a verified origin tip for review coverage. This does not change the batch or its members.',
  LaneBatchFailureRequested:
    'The lane waits for origin to accept failure results before closing the batch.',
  LaneMissingMergesRetried:
    'A durable retry record for the landing lane. The batch remains open in the lane snapshot.',
  LaneIntegrationPaused:
    'A durable pause record for the landing lane. NotificationCreated carries the user alert.',
  RemoteChangesLanded:
    'The lander records the main move. The lane snapshot arrives in ChangesUpdated.',
  MainTrusted:
    'A durable record of who trusted a commit. The version status carries what the shell shows.',
  MainFollowed:
    'A durable record consumed by the Software Factory. The shell holds no follow state.',
  MemoryExtractionFailed:
    'an exhausted extraction record for event queries and workspace learning; '
    + 'the shell holds no extraction failure count or status',
  WorkspaceRestored:
    'a restricted-boot audit record emitted before serving SSE; StreamHello owns generation '
    + 'admission and cache reconstruction, and NotificationCreated populates the Notifications panel',
  SnapshotProgress:
    'capture/check jobs are currently exposed through CLI and agent status polling; '
    + 'the shell holds no snapshot progress state',
  OwningAgentActed:
    'an audit record written before an owning agent\'s act runs; the act\'s own events '
    + 'move the shell, and the record holds no UI state',
  OwningAgentSqlExecuted:
    'an audit record of an owning agent\'s committed SQL; a direct write announces nothing '
    + 'else, and the record holds no UI state',
  SnapshotRestoreRequested:
    'the external restore journal and gateway own admission; the shell reconnects after restore',
  SnapshotChecked:
    'verification is read from the durable job; no shell view holds a check result',
  TreeBackfillStarted:
    'the record of a backfill\'s estimate and cap. The TreeBackfillProgressed frame '
    + 'the seed announces carries what the Memory page shows',
  TreeBackfillCapReached:
    'the compactor announces a TreeBackfillProgressed frame with held set right after '
    + 'it, which moves the Memory page; the notification reaches the user separately',
  TreeBackfillCapRaised:
    'the re-seed it causes announces a TreeBackfillProgressed frame with the new cap',
  TreeBackfillModelUnpriced:
    'the compactor announces a TreeBackfillProgressed frame with unpriced_model set '
    + 'right after it, and the notification reaches the user separately',
  TreeBackfillUnpricedModelAllowed:
    'the re-seed it causes announces a TreeBackfillProgressed frame without the pause',
  TreeBackfillEnded:
    'the record of what the whole backfill spent. The progress frame before it already '
    + 'shows the last tree built',
  DomainEvent:
    'a transport wrapper for a workspace-defined event, stored under the inner '
    + 'name. The shell holds no state keyed on one; apps subscribe through the SDK',
  TriggerCompleted:
    'the narrative summary of a threadless run. The row that shows an outcome '
    + 'moves on `TriggerExecuted`, which carries the ok/failed status',
  TriggerSlotsSkipped:
    'the dedup record for a skipped-slot report. `NotificationCreated` adds the paired '
    + 'notice to the Notifications panel',
  SubThreadCardOpened:
    'the event-wait dispatcher consumes the addressed relay. The original '
    + 'card event drives the source thread UI.',
  ChangeDiscarded:
    'a name shared with a ThreadEvent variant; nothing emits the SystemEvent '
    + 'form. The changes list moves on `ChangesUpdated`',
  DeviceVisible:
    'this device reporting its own visibility. The engine consumes it for '
    + 'cross-device push suppression and no surface reads it back',
  DeviceHidden: 'the other half of `DeviceVisible`',
  PluginLocalChangesMerged:
    'the audit record of what an update did to local edits. It always rides '
    + 'with `PluginInstalled`, which is what refreshes the lists',
  CredentialRevealed: 'an audit record of a read. Nothing changed',
  BackupKeyRevealed:
    'an audit record of a read. The Backup page already holds what it was '
    + 'handed, and `/backup/recipient` says whether a legacy key exists',
  HandshakeScriptScopeBound:
    'a one-time record that a script\'s minted token got a scope. Its sibling '
    + '`CredentialScopeInferred` takes an arm because the credentials list '
    + 'shows `base_url`; no surface shows this one. The Files panel\'s '
    + 'handshake banner reads `{path, exists, approved}` and moves on '
    + '`HandshakeScriptApproved`',
  HandshakeScriptInjectsBound:
    'the same one-time record for the secrets going INTO a script. No surface '
    + 'shows the injects column either, and the Files panel banner moves on '
    + '`HandshakeScriptApproved`',
  EmailSent: 'an audit record of a send. No surface lists sent mail',
  EmailMailboxChanged:
    'an audit record of brokered mailbox mutations. No surface holds mailbox contents or flags',
  EventHookRefused:
    'an audit record of a stopped event. The person sees the refusal as a toast, the '
    + 'not-ready strip or the scheduler notice; no surface lists refusals yet',
  DiagnosticBundleReceived:
    'the private diagnostic inbox is queried through the CLI; the shell holds no diagnostic bundle list',
  DiagnosticBundleDeleted:
    'the private diagnostic inbox is queried through the CLI; the shell holds no diagnostic bundle list',
  EngineSupervisorRespawned:
    'emitted at boot, for the timeline. Every client reconnecting after that '
    + 'boot re-reads its state anyway',
  ProxyModulesReloaded:
    'the proxy signer modules were reloaded in the engine. They have no page',
  WebhookDeliveriesSleptThrough:
    'a timeline record that this computer slept with a webhook on, for a '
    + 'trigger to read. ADR 0367 keeps it off the Webhooks page and the bar',
};

function read(path: string): string {
  return readFileSync(resolve(REPO_ROOT, path), 'utf8');
}

function reservedTypeNames(): string[] {
  const src = read(SYSTEM_EVENT_RS);
  const block = /pub const RESERVED_TYPE_NAMES: &'static \[&'static str\] = &\[([\s\S]*?)\n {4}\];/
    .exec(src);
  if (!block) throw new Error(`RESERVED_TYPE_NAMES not found in ${SYSTEM_EVENT_RS}`);
  return [...block[1].matchAll(/"([A-Za-z0-9_]+)"/g)].map((m) => m[1]);
}

function sseRouteFrameNames(): string[] {
  return [...read(SSE_ROUTE_RS).matchAll(/const [A-Z_]+_FRAME: &str = "([A-Za-z0-9_]+)"/g)].map(
    (m) => m[1],
  );
}

function dispatchCaseLabels(file: string, fn: string): string[] {
  const path = resolve(here, file);
  const ast = ts.createSourceFile(path, readFileSync(path, 'utf8'), ts.ScriptTarget.Latest, true);
  const decl = ast.statements.find(
    (s): s is ts.FunctionDeclaration => ts.isFunctionDeclaration(s) && s.name?.text === fn,
  );
  const dispatch = decl?.body?.statements.find(
    (s): s is ts.SwitchStatement =>
      ts.isSwitchStatement(s) && ts.isIdentifier(s.expression) && s.expression.text === 'type',
  );
  if (!dispatch) throw new Error(`no \`switch (type)\` at the top of ${fn} in ${file}`);
  return dispatch.caseBlock.clauses
    .filter(ts.isCaseClause)
    .map((clause) => {
      if (!ts.isStringLiteral(clause.expression)) {
        throw new Error(`${file}: a ${fn} case label is not a string literal`);
      }
      return clause.expression.text;
    });
}

function handledTypeNames(): Set<string> {
  return new Set(DISPATCHERS.flatMap(({ file, fn }) => dispatchCaseLabels(file, fn)));
}

describe('every SystemEvent is answered or written down', () => {
  const reserved = reservedTypeNames();
  const routeFrames = sseRouteFrameNames();
  const handled = handledTypeNames();

  it('reads a plausible list of wire names out of the Rust source', () => {
    expect(reserved.length).toBeGreaterThan(50);
    expect(reserved).toContain('TriggerUpdated');
    expect(routeFrames).toContain('Lagged');
    expect(handled.size).toBeGreaterThan(30);
  });

  it('answers no frame the engine never sends', () => {
    const sent = new Set([...reserved, ...routeFrames]);
    const phantoms = [...handled].filter((name) => !sent.has(name));
    expect(
      phantoms,
      `These arms in ${DISPATCHER_FILES} name no frame the `
      + `engine sends, so they never fire. Fix the name or drop the arm: ${phantoms.join(', ')}`,
    ).toEqual([]);
  });

  it('leaves no frame unanswered and unexplained', () => {
    const orphans = reserved.filter((name) => !handled.has(name) && !(name in NO_UI_STATE));
    expect(
      orphans,
      'These frames reach the browser and nothing reads them. Give each one an '
      + `arm in ${DISPATCHER_FILES}, or a row in NO_UI_STATE saying what `
      + `state it does not touch: ${orphans.join(', ')}`,
    ).toEqual([]);
  });

  it('keeps no excuse for a frame that is handled after all', () => {
    const stale = Object.keys(NO_UI_STATE).filter((name) => handled.has(name));
    expect(
      stale,
      'These have an arm AND a NO_UI_STATE row. Drop the row: a reason nobody '
      + `relies on is a reason nobody rechecks: ${stale.join(', ')}`,
    ).toEqual([]);
  });

  it('keeps no excuse for a frame the engine can no longer send', () => {
    const gone = Object.keys(NO_UI_STATE).filter((name) => !reserved.includes(name));
    expect(
      gone,
      `These are in NO_UI_STATE but no longer reserved by the engine: ${gone.join(', ')}`,
    ).toEqual([]);
  });

  it('names every surface this change wired, so removing one is loud', () => {
    for (const name of [
      'McpServerRegistered', 'McpServerUpdated', 'McpServerRemoved',
      'McpServerStopped', 'McpServerDisabledToolsChanged', 'McpLaunchApproved',
      'WebhookCreated', 'WebhookUpdated', 'WebhookDeleted',
      'EventHookArmed', 'EventHookDisarmed', 'EventHookRemoved', 'EventHookObserved',
      'PermissionGrantsChanged',
      'PluginInstallCanceled', 'PluginUninstallCanceled',
    ]) {
      expect(handled.has(name), `${name} lost its arm`).toBe(true);
    }
  });
});

describe('no surface answers a frame by polling instead', () => {
  const BANNED = [/setInterval\s*\(/, /'visibilitychange'/, /'focus'\s*,/];
  const SUBSCRIBERS = [
    'app-badge.ts',
    'engine-update.ts',
    'entityReferences.ts',
    '../../hooks/useVersionedRefresh.ts',
    '../../hooks/useServerBackedField.ts',
  ];

  it.each(SUBSCRIBERS)('%s refreshes from a frame, never from a clock', (file) => {
    const src = readFileSync(resolve(here, file), 'utf8');
    for (const pattern of BANNED) {
      expect(pattern.test(src), `${file} matches ${pattern}`).toBe(false);
    }
  });
});
