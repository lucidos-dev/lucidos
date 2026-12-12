import { expect, it, vi } from 'vitest';
import type { WorkspaceFont } from './appearance';

const font: WorkspaceFont = {
  id: 'ws-sample', family: 'ws-sample', label: 'Sample', stack: 'ws-sample, sans-serif',
  group: 'sans', ligatures: false,
  faces: [
    { path: 'regular.woff2', style: 'normal', weight: '400' },
    { path: 'italic.woff2', style: 'italic', weight: '400' },
  ],
};

it('registers each face once across bundles and starts loading it during registration', async () => {
  const add = vi.fn();
  const load = vi.fn(async () => {});
  vi.stubGlobal('document', { fonts: { add } });
  vi.stubGlobal('FontFace', class { load = load; });
  vi.stubGlobal('__lucidosWorkspaceFaceRegistry', undefined);
  try {
    const first = await import('./fontFaces');
    const urlFor = vi.fn((path: string) => `/fonts/${path}`);
    first.registerWorkspaceFont(font, urlFor);
    expect(add).toHaveBeenCalledTimes(font.faces.length);
    expect(load).toHaveBeenCalledTimes(font.faces.length);

    vi.resetModules();
    const second = await import('./fontFaces');
    expect(second.registerWorkspaceFont).not.toBe(first.registerWorkspaceFont);
    second.registerWorkspaceFont(font, urlFor);
    expect(second.registeredWorkspaceFaces().map(face => face.path)).toEqual(font.faces.map(face => face.path));
    expect(add).toHaveBeenCalledTimes(font.faces.length);
    expect(load).toHaveBeenCalledTimes(font.faces.length);
    expect(urlFor).toHaveBeenCalledTimes(font.faces.length);
  } finally {
    vi.unstubAllGlobals();
  }
});
