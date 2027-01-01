// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { AppFrame } from '../AppFrame';

let hosts: HTMLElement[];

function draw(host: HTMLElement, src: string): void {
  act(() => { render(<AppFrame src={src} reveal="on-load" label={{ app: 'sound', place: 'canvas' }} />, host); });
}

function mount(src: string): HTMLElement {
  const host = document.createElement('div');
  document.body.appendChild(host);
  hosts.push(host);
  draw(host, src);
  return host;
}

const frameIn = (host: HTMLElement) => host.querySelector('iframe')!;

beforeEach(() => { hosts = []; });

afterEach(() => {
  for (const host of hosts) {
    render(null, host);
    host.remove();
  }
});

describe('the name of an app frame', () => {
  it('is fresh on every mount, so back navigation matches no earlier frame', () => {
    const first = frameIn(mount('/app/sound/')).name;
    const second = frameIn(mount('/app/sound/')).name;

    expect(first).not.toBe('');
    expect(second).not.toBe('');
    expect(second).not.toBe(first);
  });

  it('is fresh again when the frame reloads on a new element', () => {
    const leaving = mount('/app/sound/?a=1');
    const waiting = mount('/app/sound/?a=2');
    const before = frameIn(waiting);

    act(() => { render(null, leaving); });

    expect(frameIn(waiting)).not.toBe(before);
    expect(frameIn(waiting).name).not.toBe(before.name);
  });

  it('holds still while the frame stays mounted', () => {
    const host = mount('/app/sound/');
    const name = frameIn(host).name;

    draw(host, '/app/sound/#part');

    expect(frameIn(host).name).toBe(name);
  });
});
