import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
// @ts-expect-error: same
import { dirname, resolve } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const SETTINGS_VIEW = readFileSync(resolve(here, '..', 'SettingsView.tsx'), 'utf8');
const PAGE = readFileSync(resolve(here, '..', 'MobileAccessPage.tsx'), 'utf8');

function stripComments(src: string): string {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^\\:])\/\/.*$/gm, '$1');
}

describe('Mobile Access reachability', () => {
  const nav = stripComments(SETTINGS_VIEW);
  const page = stripComments(PAGE);

  it('still lists the entry, rather than having quietly lost it', () => {
    expect(nav).toContain(`case 'access': return <GatewayAccessPage />;`);
  });

  it('gates the native-only CONTROLS inside the page instead', () => {
    expect(page).toContain('const showMachineHalf = local && isTauri() && enginePackaged.value;');
    expect(page).toContain('if (showMachineHalf) return tailscaleActionRow();');
  });

  it('renders Other addresses everywhere, because a URL is reporting', () => {
    expect(page).toContain('{otherAddressesSection()}');
    expect(page).not.toContain('{showMachineHalf && otherAddressesSection()}');
    expect(page).toContain('tailnetConnectRows({');
    expect(page).toContain('workspaceUrlAt(status.serve_origin, HOME_SCOPE_PATH)');
  });

  it('renders the Other addresses anchor in every state, not only when loaded', () => {
    expect(page.match(/data-search-anchor="access:addresses"/g) ?? []).toHaveLength(1);
    expect(page).toContain('const shell = (body: ComponentChildren) => (');
    expect(page).toContain(
      'return shell(<LoadableError noun="connect info" error={connectReadsError} />);',
    );
    expect(page).toContain('const settled = (body: ComponentChildren) => shell(');
    expect(page).toContain('return settled(null);');
  });

  it('scopes local URLs to this workspace without appending its route on other gateways', () => {
    expect(page).toContain('workspaceUrlAt(lan, HOME_SCOPE_PATH)');
    expect(page).toContain('local ? workspaceUrlAt(external, HOME_SCOPE_PATH) : external');
    expect(page).toContain('scope: HOME_SCOPE_PATH');
  });

  it('reports a failed load on BOTH sides instead of checking forever', () => {
    expect(page).toContain("netConfig.status === 'failed'");
    expect(page).toContain("connectInfo.status === 'failed'");
    expect(page.match(/<LoadableError noun="this machine's Tailscale state"/g) ?? []).toHaveLength(2);
  });

  it('skips the bridge fetch off the local desktop app, never the gateway HTTP reads', () => {
    const guard = page.indexOf('if (!showMachineHalf) return');
    const httpFetch = page.indexOf('getGatewayNetworkConfig(gateway)');
    const tailnetFetch = page.indexOf('getGatewayTailnetStatus(gateway)');
    const bridgeFetch = page.indexOf('getConnectInfo()');
    expect(httpFetch).toBeGreaterThan(-1);
    expect(tailnetFetch).toBeGreaterThan(-1);
    expect(guard).toBeGreaterThan(httpFetch);
    expect(guard).toBeGreaterThan(tailnetFetch);
    expect(bridgeFetch).toBeGreaterThan(guard);
    expect(page).not.toContain('Mobile access is only available in the desktop app.');
  });

  it('renders both local concerns regardless of platform', () => {
    expect(page).toContain('1. The machine running Lucidos');
    expect(page).toContain('2. This device');
    expect(page).toContain('<DeviceTailscaleRow state={device} />');
    expect(page).toContain('<DeviceStepsSection state={device} />');
  });

  it('derives both concerns from live inputs, not from a constant', () => {
    expect(page).toContain('deviceSetupState(');
    expect(page).toContain('window.location.hostname');
    expect(page).toContain('isStandalone()');
    expect(page).toContain('hostTailnetState(netConfig, ');
    expect(page).toContain('secureContext: window.isSecureContext');
  });

  it('displays the device install row and setup steps outside the explainer and native-only controls', () => {
    const device = page.indexOf('<DeviceTailscaleRow state={device} />');
    const steps = page.indexOf('<DeviceStepsSection state={device} />');
    expect(device).toBeGreaterThan(page.indexOf('</Explainer>', page.indexOf('data-search-anchor="access:tailscale"')));
    expect(steps).toBeGreaterThan(device);
    expect(page).toMatch(/2\. This device\s*<\/div>\s*<DeviceTailscaleRow state=\{device\} \/>\s*<\/div>\s*<DeviceStepsSection state=\{device\} \/>/);
  });

  it('opens the address fold in a layout effect before the search target clears', () => {
    expect(page).toMatch(/useLayoutEffect\(\(\) => \{\s*if \(addressesHit \|\| addressesFailed\) setAddressesOpen\(true\);/);
  });

  it('shows the bare Serve endpoint in the machine section, not the workspace link', () => {
    expect(page).toMatch(/Serving at <strong>\{row\.url\}<\/strong>[\s\S]*?address to open is under Other addresses/);
    expect(page).toContain('url: ts.serve_url');
    expect(page).toContain('workspaceServeUrl: status.serve_origin === null ? null : workspaceUrlAt(status.serve_origin, HOME_SCOPE_PATH)');
  });

  it('puts pending pairing requests before the code and address sections', () => {
    expect(page).toMatch(/\{local && \(\s*<>\s*<PairingRequestsSection available=\{gatewayIsOurOrigin\} \/>\s*<PairDeviceSection/);
  });

  it('never calls the reading device a phone', () => {
    expect(page).toContain('function isHandset()');
    expect(page).not.toContain('onto this phone');
    expect(page).not.toContain('This phone is set up');
  });
});
