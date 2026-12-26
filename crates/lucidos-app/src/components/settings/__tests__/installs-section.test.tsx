import { describe, it, expect } from 'vitest';
import type { ComponentChildren, VNode } from 'preact';
import { installRow, installConflictNotice } from '../InstallsSection';
import type { InstallRecord } from '../../../api/client/control';

function vnodeToText(node: ComponentChildren): string {
  if (node === null || node === undefined || typeof node === 'boolean') return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(vnodeToText).join('');
  const v = node as VNode<Record<string, unknown>>;
  const props = (v.props ?? {}) as Record<string, unknown>;
  const cls = typeof props.class === 'string' ? ` class="${props.class}"` : '';
  const tag = typeof v.type === 'string' ? v.type : ((v.type as { name?: string })?.name ?? 'C');
  return `<${tag}${cls}>${vnodeToText(props.children as ComponentChildren)}</${tag}>`;
}

function record(over: Partial<InstallRecord> = {}): InstallRecord {
  return {
    kind: 'desktop-app',
    name: 'Lucidos.app in /Applications',
    root: '/Applications/Lucidos.app',
    version: '0.36.0',
    data_dir: '/Users/me/Library/Application Support/com.lucidos.app',
    port: 5252,
    agents: [],
    running_here: false,
    removal: 'Open Lucidos and choose Uninstall Lucidos from the Lucidos menu.',
    ...over,
  };
}

describe('installRow', () => {
  it('names the install, its kind, its version and its port', () => {
    const text = vnodeToText(installRow(record()));

    expect(text).toContain('Lucidos.app in /Applications');
    expect(text).toContain('Desktop app');
    expect(text).toContain('version 0.36.0');
    expect(text).toContain('port 5252');
    expect(text).toContain('/Applications/Lucidos.app');
  });

  it('says "unknown" rather than guessing a version or a port', () => {
    const text = vnodeToText(installRow(record({ version: null, port: null })));

    expect(text).toContain('version unknown');
    expect(text).toContain('port unknown');
  });

  it('shows the wire kind if the gateway names a newer install kind', () => {
    const kind = 'future-install' as InstallRecord['kind'];
    const text = vnodeToText(installRow(record({ kind })));
    expect(text).toContain('<span class="list-row-type">future-install</span>');
  });

  it('marks the one serving this workspace', () => {
    const live = vnodeToText(installRow(record({ running_here: true })));
    expect(live).toContain('<span class="install-live">Serving this workspace</span>');
    expect(live).toContain('class="list-row-name install-row-name"');
    expect(vnodeToText(installRow(record()))).not.toContain('Serving this workspace');
  });

  it('names each job that can start the install on its own', () => {
    const text = vnodeToText(
      installRow(
        record({
          kind: 'headless-installer',
          name: 'install.sh instance "default"',
          agents: [
            {
              label: 'com.lucidos.gateway.default',
              path: '/Users/me/Library/LaunchAgents/com.lucidos.gateway.default.plist',
              manager: 'launchd',
            },
          ],
        }),
      ),
    );

    expect(text).toContain('Installer');
    expect(text).toContain('Starts on its own');
    expect(text).toContain('com.lucidos.gateway.default');
  });

  it('says how to remove it only when its port is contended', () => {
    expect(vnodeToText(installRow(record()))).not.toContain('To remove');

    const text = vnodeToText(installRow(record(), false, true));
    expect(text).toContain('To remove');
    expect(text).toContain('Uninstall Lucidos from the Lucidos menu');
  });

  it('offers Copy only for a removal that is a shell command', () => {
    expect(vnodeToText(installRow(record(), false, true))).not.toContain('Copy');

    const command = 'curl -fsSL https://example.com/install.sh | sh -s -- --uninstall';
    const text = vnodeToText(
      installRow(record({ kind: 'headless-installer', removal: command }), false, true),
    );
    expect(text).toContain(`<code>${command}</code>`);
    expect(text).toContain('Copy');
  });

  it('draws a placeholder from its own markup', () => {
    const text = vnodeToText(installRow(undefined, true));

    expect(text).toContain('list-row');
    expect(text).toContain('version unknown');
    expect(text).not.toContain('Starts on its own');
  });
});

describe('installConflictNotice', () => {
  it('names the port and how many installs want it', () => {
    const text = vnodeToText(
      installConflictNotice({
        port: 5252,
        installs: ['Lucidos.app in /Applications', 'install.sh instance "default"'],
      }),
    );

    expect(text).toContain('port 5252');
    expect(text).toContain('2 installs');
    expect(text).toContain('whichever started first wins');
  });
});
