// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { resolveOverlayMount } from './appFullscreenHost';

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.replaceChildren();
});

function mountFullscreenPanel(): [panel: HTMLElement, mount: HTMLElement] {
  const panel = document.createElement('section');
  panel.dataset.role = 'app-ui-panel';
  const mount = document.createElement('div');
  mount.dataset.overlayLayer = '';
  panel.append(mount);
  document.body.append(panel);
  return [panel, mount];
}

it('resolves the mount from the current fullscreen DOM after a panel replacement', () => {
  const [firstPanel, firstMount] = mountFullscreenPanel();
  const [secondPanel, secondMount] = mountFullscreenPanel();
  const fullscreen = { fullscreenElement: firstPanel };
  vi.stubGlobal('document', fullscreen);
  expect(resolveOverlayMount()).toBe(firstMount);

  firstPanel.remove();
  fullscreen.fullscreenElement = secondPanel;
  expect(resolveOverlayMount()).toBe(secondMount);
});
