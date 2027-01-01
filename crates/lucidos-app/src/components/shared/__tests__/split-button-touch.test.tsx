// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { SplitButton } from '../SplitButton';

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
});

function draw(faceOpensMenu: boolean, onPrimary = () => {}) {
  act(() => {
    render(
      <SplitButton
        primaryLabel="Submit"
        primaryClassName="action-btn"
        onPrimary={onPrimary}
        caretClassName="action-btn"
        caretAriaLabel="More"
        faceOpensMenu={faceOpensMenu}
        menuItems={[{ key: 'discard', label: 'Discard', className: 'action-btn', onClick: () => {} }]}
      />,
      host,
    );
  });
}

function liftWithoutClick(el: Element): void {
  act(() => {
    el.dispatchEvent(new Event('touchend', { bubbles: true, cancelable: true }));
  });
}

function click(el: Element): void {
  act(() => {
    el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  });
}

const row = () => document.querySelector<HTMLButtonElement>('.split-button-menu [role="menuitem"]');

describe.each([
  { control: 'the round button', faceOpensMenu: true, selector: '.split-button-whole' },
  { control: 'the caret beside a labelled face', faceOpensMenu: false, selector: '.split-button-caret' },
])('$control on touch', ({ faceOpensMenu, selector }) => {
  it('opens its menu when WebKit drops the click', () => {
    draw(faceOpensMenu);
    liftWithoutClick(host.querySelector(selector)!);
    expect(row()).not.toBeNull();
  });

  it('opens its menu once when the click follows', () => {
    draw(faceOpensMenu);
    liftWithoutClick(host.querySelector(selector)!);
    click(host.querySelector(selector)!);
    expect(row()).not.toBeNull();
  });
});

it('acts from a labelled face on the click alone', () => {
  const onPrimary = vi.fn();
  draw(false, onPrimary);
  const face = host.querySelector('.split-button-primary')!;
  liftWithoutClick(face);
  expect(onPrimary).not.toHaveBeenCalled();
  click(face);
  expect(onPrimary).toHaveBeenCalledTimes(1);
});
