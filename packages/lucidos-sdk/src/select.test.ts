// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act } from 'preact/test-utils';
import { overlayStack } from '../../../crates/lucidos-app/src/store/overlayStack';
import { enhanceSelects, Select, type SelectInstance } from './select';

const instances: SelectInstance[] = [];
afterEach(() => {
  act(() => instances.splice(0).forEach(instance => instance.destroy()));
  document.body.replaceChildren();
  vi.restoreAllMocks();
});

function setup(html: string) {
  document.body.innerHTML = html;
  const [instance] = enhanceSelects();
  instances.push(instance);
  return {
    instance,
    native: document.querySelector('select')!,
    trigger: instance.element.querySelector('button')!,
  };
}

const listbox = () => document.querySelector('[role="listbox"]');
const active = (trigger: HTMLElement) => document.getElementById(trigger.getAttribute('aria-activedescendant') ?? '');
function key(target: HTMLElement, value: string) {
  const event = new KeyboardEvent('keydown', { key: value, bubbles: true, cancelable: true });
  act(() => { target.dispatchEvent(event); });
  return event;
}

it('opens at the typed match, retains focus, and separates highlight from selection', () => {
  const time = vi.spyOn(performance, 'now').mockReturnValue(100);
  const onChange = vi.fn();
  const instance = Select.create({
    id: 'fruit', ariaLabel: 'Fruit', value: 'apple', onChange,
    options: [{ value: 'apple', label: 'Apple' }, { value: 'berry', label: 'Berry', disabled: true },
      { value: 'banana', label: 'Banana' }, { value: 'cherry', label: 'Cherry' }],
  });
  instances.push(instance);
  document.body.append(instance.element);
  const trigger = instance.element.querySelector('button')!;
  trigger.focus();
  expect(trigger.id).toBe('fruit');
  expect(trigger.getAttribute('role')).toBe('combobox');
  expect(trigger.getAttribute('aria-label')).toBe('Fruit');
  key(trigger, 'b');
  expect(document.activeElement).toBe(trigger);
  expect(listbox()?.id).toBe(trigger.getAttribute('aria-controls'));
  expect(active(trigger)?.textContent).toBe('Banana');
  expect(active(trigger)?.getAttribute('aria-selected')).toBe('false');
  expect(listbox()?.querySelector('[aria-selected="true"]')?.textContent).toBe('Apple');
  expect(listbox()?.querySelector('[aria-disabled="true"]')?.textContent).toBe('Berry');
  time.mockReturnValue(599);
  key(trigger, 'a');
  expect(active(trigger)?.textContent).toBe('Banana');
  time.mockReturnValue(1100);
  key(trigger, 'a');
  expect(active(trigger)?.textContent).toBe('Apple');
  key(trigger, 'End');
  expect(active(trigger)?.textContent).toBe('Cherry');
  expect(key(trigger, 'Tab').defaultPrevented).toBe(false);
  expect(instance.getValue()).toBe('apple');
  expect(listbox()).toBeNull();
  key(trigger, 'ArrowUp');
  key(trigger, 'Home');
  expect(active(trigger)?.textContent).toBe('Apple');
  key(trigger, 'ArrowDown');
  key(trigger, ' ');
  expect(instance.getValue()).toBe('banana');
  expect(onChange).toHaveBeenCalledExactlyOnceWith('banana', { value: 'banana', label: 'Banana' });
});

it('keeps duplicate-valued options navigable and commits the highlighted native row', () => {
  const { native, trigger } = setup(`<select class="lucidos-select">
    <option value="same">First</option><option value="same">Second</option><option value="other">Third</option>
  </select>`);
  key(trigger, 'ArrowDown');
  key(trigger, 'ArrowDown');
  expect(active(trigger)?.textContent).toBe('Second');
  key(trigger, 'Enter');
  expect(native.selectedIndex).toBe(1);
  expect(trigger.querySelector('.lucidos-select-label')?.textContent).toBe('Second');
  key(trigger, 'ArrowDown');
  expect(listbox()?.classList.contains('lucidos-select-menu')).toBe(true);
  expect(active(trigger)?.getAttribute('aria-selected')).toBe('true');
  key(trigger, 'ArrowDown');
  expect(active(trigger)?.textContent).toBe('Third');
});

it('leaves focus where a keyboard change listener places it', () => {
  const { native, trigger } = setup(`<select class="lucidos-select">
    <option value="first">First</option><option value="second">Second</option>
  </select><input>`);
  const nextField = document.querySelector('input')!;
  native.addEventListener('change', () => nextField.focus());
  trigger.focus();
  key(trigger, 'ArrowDown');
  key(trigger, 'ArrowDown');
  key(trigger, 'Enter');
  expect(native.value).toBe('second');
  expect(document.activeElement).toBe(nextField);
});

it('retains a placeholder for a blank label without discarding the empty value', () => {
  const { instance, trigger } = setup(`<select class="lucidos-select" data-placeholder="Choose…"><option value=""></option></select>`);
  expect(instance.getValue()).toBe('');
  expect(trigger.classList.contains('lucidos-select-trigger')).toBe(true);
  expect(trigger.querySelector('.lucidos-select-placeholder')?.textContent).toBe('Choose…');
});

it('updates native FormData synchronously without input or change events', () => {
  const { instance, native } = setup(`<form><select class="lucidos-select" name="status">
    <option value="">Unset</option><option value="done">Done</option></select></form>`);
  const event = vi.fn();
  native.addEventListener('change', event);
  native.addEventListener('input', event);
  expect(instance.getValue()).toBe('');
  instance.setValue('done');
  expect(instance.getValue()).toBe('done');
  expect(new FormData(native.form!).get('status')).toBe('done');
  instance.setValue('');
  expect(instance.getValue()).toBe('');
  expect(new FormData(native.form!).get('status')).toBe('');
  expect(event).not.toHaveBeenCalled();
});

it('transfers native naming, focuses on label/invalid, observes updates, and restores on destroy', async () => {
  const { instance, native, trigger } = setup(`<form><fieldset>
    <label for="status">Status</label><select required class="lucidos-select" id="status" aria-label="Status picker">
    <option value="">Unset</option><optgroup label="Closed" disabled><option value="done">Done</option></optgroup>
    </select></fieldset></form>`);
  const label = document.querySelector('label')!;
  expect(trigger.getAttribute('aria-label')).toBe('Status picker');
  expect(trigger.getAttribute('aria-required')).toBe('true');
  label.click();
  expect(document.activeElement).toBe(trigger);
  const unrelated = document.createElement('input');
  document.body.append(unrelated);
  unrelated.focus();
  expect(native.form!.checkValidity()).toBe(false);
  expect(document.activeElement).toBe(unrelated);
  expect(trigger.getAttribute('aria-invalid')).toBe('true');
  native.focus();
  expect(document.activeElement).toBe(trigger);
  key(trigger, 'ArrowDown');
  expect(listbox()?.querySelector('[aria-disabled="true"]')?.textContent).toBe('Done');
  await act(async () => {
    native.required = false;
    native.setAttribute('aria-labelledby', label.id);
    native.querySelector('optgroup')!.disabled = false;
    native.add(new Option('Archived', 'archived'));
  });
  expect(trigger.hasAttribute('aria-required')).toBe(false);
  expect(trigger.getAttribute('aria-labelledby')).toBe(label.id);
  expect(listbox()?.querySelector('[aria-disabled="true"]')).toBeNull();
  expect(listbox()?.textContent).toContain('Archived');
  await act(async () => { document.querySelector('fieldset')!.disabled = true; });
  expect(trigger.disabled).toBe(true);
  expect(listbox()).toBeNull();
  await act(async () => { document.querySelector('fieldset')!.disabled = false; });
  act(() => { instance.setValue('archived'); });
  await act(async () => {
    native.form!.reset();
    await new Promise(resolve => setTimeout(resolve, 0));
  });
  expect(instance.getValue()).toBe('');
  expect(trigger.querySelector('.dropdown-sizer > :first-child')?.textContent).toBe('Unset');
  act(() => instance.destroy());
  expect(native.style.display).toBe('');
  expect(native.hasAttribute('aria-hidden')).toBe(false);
  expect(label.htmlFor).toBe('status');
  instances.push(...enhanceSelects());
  expect(enhanceSelects()).toEqual([]);
});

const hiddenOpacity = (native: HTMLSelectElement) => getComputedStyle(native).opacity;

it('hides the native select without any stylesheet and restores its inline styles', () => {
  const { instance, native } = setup('<select class="lucidos-select" style="color: red; opacity: 0.5"><option>First</option></select>');
  expect(hiddenOpacity(native)).toBe('0');
  expect(getComputedStyle(native).position).toBe('absolute');
  expect(native.style.color).toBe('red');
  expect(document.querySelectorAll('style')).toHaveLength(0);
  act(() => instance.destroy());
  expect(native.style.cssText).toBe('color: red; opacity: 0.5;');
  expect(hiddenOpacity(native)).toBe('0.5');
});

it('keeps the native select hidden over an app style rewrite and restores the rewrite', async () => {
  const { instance, native } = setup('<select class="lucidos-select" style="opacity: 0.5"><option>First</option></select>');
  native.style.cssText = 'width: 100%; opacity: 1';
  await Promise.resolve();
  expect(hiddenOpacity(native)).toBe('0');
  expect(getComputedStyle(native).position).toBe('absolute');
  act(() => instance.destroy());
  expect(native.style.cssText).toBe('width: 100%; opacity: 1;');
});

it('keeps an app style rewrite made just before destroy', () => {
  const { instance, native } = setup('<select class="lucidos-select" style="opacity: 0.5"><option>First</option></select>');
  native.style.cssText = 'width: 100%; opacity: 1';
  act(() => instance.destroy());
  expect(native.style.cssText).toBe('width: 100%; opacity: 1;');
});

it('hides native selects inside shadow roots', () => {
  const host = document.body.appendChild(document.createElement('div'));
  const shadow = host.attachShadow({ mode: 'open' });
  shadow.innerHTML = '<select class="lucidos-select"><option>First</option></select>';
  instances.push(...enhanceSelects(shadow));
  expect(hiddenOpacity(shadow.querySelector('select')!)).toBe('0');
});

it('lets concurrently open menus settle without remeasuring each other', async () => {
  const frames: FrameRequestCallback[] = [];
  vi.spyOn(window, 'requestAnimationFrame').mockImplementation(frame => frames.push(frame));
  vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});
  const [first, second] = ['First', 'Second'].map(label => {
    const instance = Select.create({ options: [{ value: label, label }], ariaLabel: label });
    instances.push(instance);
    document.body.append(instance.element);
    return instance;
  });
  act(() => first.open());
  act(() => second.open());
  expect(document.querySelectorAll('[role="listbox"]')).toHaveLength(2);
  for (let round = 0; round < 5; round++) {
    await act(async () => {
      frames.splice(0).forEach(frame => frame(0));
      await new Promise(resolve => setTimeout(resolve, 0));
    });
  }
  expect(frames).toHaveLength(0);
});

it('leaves template fields native until their form is mounted', () => {
  const template = document.createElement('template');
  template.innerHTML = '<form><select class="lucidos-select" name="choice"><option value="a">A</option></select></form>';
  expect(enhanceSelects(template.content)).toEqual([]);
  document.body.append(template.content);
  const form = document.querySelector('form')!;
  const [instance] = enhanceSelects(form);
  instances.push(instance);
  expect(form.querySelector('[role="combobox"]')).toBeTruthy();
  expect(new FormData(form).get('choice')).toBe('a');
});

it('skips native listboxes and allows imperative updates while open', () => {
  document.body.innerHTML = '<select class="lucidos-select" multiple></select><select class="lucidos-select" size="3"></select>';
  expect(enhanceSelects()).toEqual([]);
  const onChange = vi.fn();
  const instance = Select.create({ options: [{ value: 'old', label: 'Old' }], onChange, ariaLabelledBy: 'field' });
  instances.push(instance);
  document.body.append(instance.element);
  expect(instance.element.querySelector('button')?.getAttribute('aria-labelledby')).toBe('field');
  act(() => instance.open());
  act(() => instance.setOptions([{ value: 'new', label: 'New' }]));
  act(() => instance.setValue('new'));
  expect(instance.getValue()).toBe('new');
  expect(listbox()?.querySelector('[aria-selected="true"]')?.textContent).toBe('New');
  expect(onChange).not.toHaveBeenCalled();
  act(() => instance.setDisabled(true));
  expect(listbox()).toBeNull();
});

it('applies imperative open and close in order and removes a detached trigger’s portal', async () => {
  const { instance, trigger } = setup('<select class="lucidos-select"><option>First</option></select>');
  act(() => {
    instance.open();
    instance.close();
  });
  expect(listbox()).toBeNull();
  act(() => instance.open());
  expect(overlayStack.value).toHaveLength(1);
  await act(async () => { instance.element.remove(); });
  expect(listbox()).toBeNull();
  expect(overlayStack.value).toHaveLength(0);
  expect(trigger.getAttribute('aria-expanded')).toBe('false');
  document.body.append(instance.element);
  act(() => instance.open());
  expect(listbox()).not.toBeNull();
});

const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
const shown = (instance: SelectInstance) => instance.element.querySelector('.lucidos-select-label')?.textContent;

it('keeps an enhanced field through detach and reattach and releases a field removed alone', async () => {
  const { native, instance } = setup('<form><select class="lucidos-select"><option>First</option></select></form>');
  const form = native.form!;
  form.remove();
  await settle();
  document.body.append(form);
  await settle();
  expect(native.dataset.lucidosEnhanced).toBe('true');
  expect(instance.element.isConnected).toBe(true);
  native.remove();
  await settle();
  expect(native.hasAttribute('data-lucidos-enhanced')).toBe(false);
  expect(instance.element.isConnected).toBe(false);
  form.innerHTML = '<select class="lucidos-select"><option>Replacement</option></select>';
  const [replacement] = enhanceSelects(form);
  instances.push(replacement);
  expect(replacement.getValue()).toBe('Replacement');
});

it('dims disabled options instead of drawing them as section headers', () => {
  const { trigger } = setup('<select class="lucidos-select"><option disabled>Sold out</option><option>Open</option></select>');
  key(trigger, 'ArrowDown');
  const disabled = listbox()!.querySelector('[aria-disabled="true"]')!;
  expect(disabled.classList.contains('disabled')).toBe(true);
  expect(disabled.classList.contains('dropdown-option-header')).toBe(false);
});

it('keeps a cleared or missing value cleared when native options are replaced', () => {
  const { instance, native } = setup('<select class="lucidos-select"><option>First</option><option>Second</option></select>');
  act(() => instance.setValue(undefined));
  act(() => instance.setOptions([{ value: 'a', label: 'A' }, { value: 'b', label: 'B' }]));
  expect(native.selectedIndex).toBe(-1);
  act(() => instance.setValue('b'));
  act(() => instance.setOptions([{ value: 'a', label: 'A' }, { value: 'b', label: 'B again' }]));
  expect(instance.getValue()).toBe('b');
  act(() => instance.setOptions([{ value: 'c', label: 'C' }]));
  expect(native.selectedIndex).toBe(-1);
  expect(instance.getValue()).toBeUndefined();
});

it('shows no stale raw value when a programmatic value has no option', () => {
  const instance = Select.create({ value: 'gone', options: [{ value: 'kept', label: 'Kept' }], ariaLabel: 'Pick' });
  instances.push(instance);
  document.body.append(instance.element);
  expect(shown(instance)).toBe('');
});

it('updates the automatically associated accessible name when the label id changes', async () => {
  const { trigger } = setup('<label id="before" for="choice">Choice</label><select id="choice" class="lucidos-select"><option>A</option></select>');
  expect(trigger.getAttribute('aria-labelledby')).toBe('before');
  await act(async () => { document.querySelector('label')!.id = 'after'; });
  expect(trigger.getAttribute('aria-labelledby')).toBe('after');
});

it('closes the menu when its trigger becomes inert or hidden, without checkVisibility', async () => {
  const { instance, trigger } = setup('<section><select class="lucidos-select"><option>First</option></select></section>');
  const section = document.querySelector('section')!;
  act(() => instance.open());
  section.setAttribute('inert', '');
  await settle();
  expect(listbox()).toBeNull();
  section.removeAttribute('inert');
  act(() => instance.open());
  Object.assign(trigger, { checkVisibility: undefined });
  section.hidden = true;
  await settle();
  expect(listbox()).toBeNull();
});

it('places a shadow-root Select menu in its modal dialog and releases it when the dialog closes', async () => {
  const closest = Element.prototype.closest;
  vi.spyOn(Element.prototype, 'closest').mockImplementation(function (this: Element, selector: string) {
    return closest.call(this, selector === 'dialog:modal' ? 'dialog[open]' : selector);
  });
  document.body.innerHTML = '<dialog open><div id="host"></div></dialog>';
  const dialog = document.querySelector('dialog')!;
  const shadow = document.querySelector('#host')!.attachShadow({ mode: 'open' });
  shadow.innerHTML = '<select class="lucidos-select"><option>First</option></select>';
  const [instance] = enhanceSelects(shadow);
  instances.push(instance);
  act(() => instance.open());
  expect(listbox()?.parentElement).toBe(dialog);
  dialog.removeAttribute('open');
  await settle();
  expect(listbox()).toBeNull();
});

it('resets and releases enhanced fields inside a shadow root', async () => {
  const shadow = document.body.appendChild(document.createElement('div')).attachShadow({ mode: 'open' });
  shadow.innerHTML = '<form><select class="lucidos-select"><option value="a">A</option><option value="b">B</option></select></form>';
  const [instance] = enhanceSelects(shadow);
  instances.push(instance);
  const native = shadow.querySelector('select')!;
  act(() => instance.setValue('b'));
  native.form!.reset();
  await settle();
  expect(shown(instance)).toBe('A');
  native.remove();
  await settle();
  expect(instance.element.isConnected).toBe(false);
});

it('consumes only the open Select Escape before document shortcuts', () => {
  const { instance, trigger } = setup('<select class="lucidos-select"><option>First</option></select>');
  const forwarded = vi.fn();
  window.addEventListener('keydown', forwarded);
  try {
    act(() => instance.open());
    expect(overlayStack.value).toHaveLength(1);
    expect(key(trigger, 'Escape').defaultPrevented).toBe(true);
    expect(forwarded).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(trigger);
    expect(listbox()).toBeNull();
    expect(overlayStack.value).toHaveLength(0);
    key(trigger, 'Escape');
    expect(forwarded).toHaveBeenCalledOnce();
  } finally {
    window.removeEventListener('keydown', forwarded);
  }
});
