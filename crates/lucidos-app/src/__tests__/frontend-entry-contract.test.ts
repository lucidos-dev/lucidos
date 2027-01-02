import { describe, expect, it } from 'vitest';
import entry from '../main.tsx?raw';
import shell from '../shellStartup.ts?raw';
import enter from '../store/enterWorkspace.ts?raw';

function expectBefore(source: string, earlier: string, later: string): void {
  const from = source.indexOf(earlier);
  const to = source.indexOf(later);
  expect(from, earlier).toBeGreaterThanOrEqual(0);
  expect(to, later).toBeGreaterThan(from);
}

const boot = entry.slice(entry.indexOf('async function boot()'));

describe('frontend startup wiring', () => {
  it('installs workspace storage before evaluating modules that read it', () => {
    expect(entry.trimStart()).toMatch(/^import ['"]\.\/utils\/workspaceStorage\.install['"]/);
  });

  it('imports the badge overrides last and resolves status bar tint after the CSS imports', () => {
    const cssImports = Array.from(entry.matchAll(/^import ['"](.+\.css)['"];$/gm), ([, name]) => name);
    expect(cssImports.length).toBeGreaterThan(1);
    expect(cssImports[cssImports.length - 1]).toBe('./styles/badges.css');
    expectBefore(entry, "import './styles/badges.css'", 'paintThemeColor();');
  });

  it('awaits picker worker retirement before handing boot over to the picker or resuming a workspace', () => {
    expectBefore(boot, 'await launch.lucidosRemoteClientReady', 'if (launch.lucidosWorkspaceResume)');
    expectBefore(boot, 'await launch.lucidosRemoteClientReady', '<WorkspacePicker />');
  });

  it('uses the routed device before starting the client and does not undo gateway adoption', () => {
    expectBefore(boot, 'await bindRememberedWorkspace()', 'await adoptWorkspaceDeviceId(identity)');
    expectBefore(boot, 'await adoptWorkspaceDeviceId(identity)', 'startPage()');
    expect(enter).toMatch(/if \([^\n]*!namedByGateway\) await reconcileDesktopDeviceId\(workspace\)/);
  });

  it('shows the native launch window before the pre-gateway path returns and keeps its heartbeat', () => {
    expectBefore(boot, 'if (isTauri()) windowReadyToShow();', 'if (isTauriPreGatewayEntry())');
    expect(boot).toMatch(/if \(isTauriPreGatewayEntry\(\)\) \{\s*stayOnStartingSplash\(\);\s*return;/);
    expect(entry).toMatch(/function stayOnStartingSplash\(\): void \{[^}]*startPageHeartbeat\(\)/);
  });

  it('replays pending scroll calls at the start of shell startup, before rendering the app', () => {
    expect(shell).toMatch(/export function startShell\(\): \(\) => void \{\s*provideScrollState\(/);
    expect(entry).toMatch(/import\('\.\/App'\)\.then\(\(m\) => \{\s*hmrTeardowns\.push\(m\.startShell\(\)\)/);
  });

  it('installs the frame bridge and pane tracking inside synchronous shell startup', () => {
    const startup = shell.slice(shell.indexOf('export function startShell()'));
    expectBefore(startup, 'installAppBridge(),', 'return () =>');
    expectBefore(startup, 'installPaneFocusTracking(),', 'return () =>');
    expect(entry).toMatch(/hmrTeardowns\.push\(m\.startShell\(\)\);\s*handOverBootOwnership\(\);\s*return m\.App/);
  });
});

describe('Vite hot updates', () => {
  it('drains client and shell teardowns from the entry’s one dispose callback', () => {
    expect(entry.match(/import\.meta\.hot\??\.dispose\(/g)).toHaveLength(1);
    expect(entry).toMatch(/import\.meta\.hot\?\.dispose\(\(\) => \{\s*for \(const stop of hmrTeardowns\.splice\(0\)\) stop\(\)/);
    expect(entry).toContain('hmrTeardowns.push(startPage())');
    expect(entry).toContain('hmrTeardowns.push(m.startShell())');
  });

  it('does not reload an open workspace on full reload or websocket disconnect', () => {
    expect(entry).toMatch(/hot\.on\('vite:beforeFullReload', \(\) => \{\s*updateAvailable\.value = true;\s*throw /);
    expect(entry).toMatch(/hot\.on\('vite:ws:disconnect', \(\) => \{\s*throw /);
  });
});
