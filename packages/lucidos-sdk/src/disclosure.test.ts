// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { Disclosure, enhanceDisclosures, type DisclosureInstance } from './disclosure';

const instances: DisclosureInstance[] = [];
afterEach(() => {
  instances.splice(0).forEach(instance => instance.destroy());
  document.documentElement.removeAttribute('data-motion');
  document.body.replaceChildren();
  vi.restoreAllMocks();
  Reflect.deleteProperty(HTMLElement.prototype, 'animate');
});

const markup = `<section data-lucidos-disclosure>
  <button class="disclosure-trigger">Details</button>
  <div class="disclosure" hidden><div class="disclosure-body"><input value="draft"></div></div>
</section>`;

function mount(count = 1) {
  document.body.innerHTML = markup.repeat(count);
  const found = enhanceDisclosures(document.body);
  instances.push(...found);
  return found;
}

it('retains app DOM, moves focus out before closing, and restores markup on destroy', () => {
  const [instance] = mount();
  const { trigger, panel } = instance;
  expect(enhanceDisclosures()).toEqual([]);
  expect(trigger.getAttribute('aria-controls')).toBe(panel.id);
  expect(trigger.getAttribute('aria-expanded')).toBe('false');
  trigger.click();
  expect(trigger.getAttribute('aria-expanded')).toBe('true');
  expect(panel.hidden).toBe(false);
  const input = panel.querySelector('input')!;
  input.value = 'keep this';
  input.focus();
  instance.setOpen(false);
  expect(document.activeElement).toBe(trigger);
  expect(panel.hidden).toBe(true);
  expect(panel.hasAttribute('inert')).toBe(true);
  expect(panel.querySelector('input')).toBe(input);
  instance.toggle();
  expect(input.value).toBe('keep this');
  instance.destroy();
  expect(trigger.hasAttribute('aria-controls')).toBe(false);
  expect(panel.id).toBe('');
  expect(panel.hidden).toBe(true);
  instances.push(...enhanceDisclosures());
  expect(enhanceDisclosures()).toEqual([]);
});

it('hides a collapsed panel over app display styles without a stylesheet and restores them', () => {
  document.body.innerHTML = markup;
  const panel = document.querySelector<HTMLElement>('.disclosure')!;
  panel.style.display = 'grid';
  const [instance] = enhanceDisclosures();
  instances.push(instance);
  expect(getComputedStyle(panel).display).toBe('none');
  expect(document.querySelectorAll('style')).toHaveLength(0);
  instance.setOpen(true, { instant: true });
  expect(getComputedStyle(panel).display).toBe('grid');
  instance.setOpen(false, { instant: true });
  expect(getComputedStyle(panel).display).toBe('none');
  instance.destroy();
  expect(panel.style.cssText).toBe('display: grid;');
});

it('keeps a collapsed panel hidden over an app display write and opens to the written display', async () => {
  document.body.innerHTML = markup;
  const panel = document.querySelector<HTMLElement>('.disclosure')!;
  panel.style.display = 'grid';
  const [instance] = enhanceDisclosures();
  instances.push(instance);
  panel.style.display = 'flex';
  await Promise.resolve();
  expect(getComputedStyle(panel).display).toBe('none');
  instance.setOpen(true, { instant: true });
  expect(getComputedStyle(panel).display).toBe('flex');
  instance.setOpen(false, { instant: true });
  panel.style.display = 'block';
  instance.setOpen(true, { instant: true });
  expect(getComputedStyle(panel).display).toBe('block');
});

it('groups existing instances without remounting their panels and detaches the group', () => {
  const [first, second] = mount(2);
  first.setOpen(true);
  second.setOpen(true);
  const ungroup = Disclosure.group([first, second, second]);
  expect(first.open).toBe(true);
  expect(second.open).toBe(false);
  second.trigger.click();
  expect(first.open).toBe(false);
  expect(second.open).toBe(true);
  ungroup();
  first.setOpen(true);
  expect(second.open).toBe(true);
});

type PendingAnimation = { finish(): void; cancel(): void; timing: KeyframeAnimationOptions };
function mockRoll() {
  const animations: PendingAnimation[] = [];
  const animate = vi.fn((_frames: Keyframe[], timing: KeyframeAnimationOptions) => {
    let finish!: () => void;
    let cancel!: () => void;
    const finished = new Promise<void>((resolve, reject) => { finish = resolve; cancel = reject; });
    const animation = { timing, finished, finish, cancel: vi.fn(cancel) };
    animations.push(animation);
    return animation;
  });
  Object.defineProperty(HTMLElement.prototype, 'animate', { configurable: true, value: animate });
  const rect = new DOMRect(0, 20, 300, 120);
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(rect);
  return { animations, animate };
}

it('shares the roll, reverses in flight, and safely settles detached panels', async () => {
  const { animations, animate } = mockRoll();
  const [instance] = mount();
  instance.setOpen(true);
  await Promise.resolve();
  expect(animate).toHaveBeenCalledTimes(2);
  expect(instance.panel.classList.contains('is-rolling')).toBe(true);
  instance.setOpen(false);
  await Promise.resolve();
  expect(animations[0].cancel).toHaveBeenCalledOnce();
  expect(animations[2].timing.fill).toBe('forwards');
  expect(instance.panel.hasAttribute('inert')).toBe(true);
  expect(instance.panel.hidden).toBe(false);
  instance.setOpen(true);
  await Promise.resolve();
  expect(animations[2].cancel).toHaveBeenCalledOnce();
  animations.slice(4).forEach(animation => animation.finish());
  await Promise.resolve();
  await Promise.resolve();
  expect(instance.panel.classList.contains('is-rolling')).toBe(false);
  expect(instance.panel.hidden).toBe(false);
  instance.setOpen(false);
  instance.panel.remove();
  await Promise.resolve();
  expect(animate).toHaveBeenCalledTimes(6);
  expect(instance.panel.hidden).toBe(true);
});

it('snaps both ways under reduced motion or explicit instant', async () => {
  const { animate } = mockRoll();
  const [instance] = mount();
  document.documentElement.setAttribute('data-motion', 'reduce');
  instance.setOpen(true);
  expect(instance.panel.hidden).toBe(false);
  document.documentElement.removeAttribute('data-motion');
  instance.setOpen(false, { instant: true });
  expect(instance.panel.hidden).toBe(true);
  await Promise.resolve();
  expect(animate).not.toHaveBeenCalled();
});
