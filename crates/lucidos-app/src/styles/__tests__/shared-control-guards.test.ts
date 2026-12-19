import { describe, expect, it } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
import { cssRules, REPO_ROOT, selectorList } from './css-rule-helpers';

const sheet = (file: string) => cssRules(readFileSync(`${REPO_ROOT}/crates/lucidos-app/src/styles/${file}`, 'utf8'));
const rules = sheet('global/shared-components.css');
const props = (selector: string, media = '') => {
  const matches = rules.filter(rule => rule.atRules === media && selectorList(rule.selector).includes(selector));
  return matches.length ? new Map(matches.flatMap(rule => [...rule.props])) : undefined;
};

describe('shared controls in the shell and app frames', () => {
  it.each([
    '.segmented-btn:focus-visible',
    '.toggle-switch input:focus-visible + .toggle-slider',
    '.action-btn:focus-visible',
  ])('draws the focus band and forced-colors outline on %s', selector => {
    const focus = props(selector);
    expect(focus?.get('outline')).toMatch(/solid transparent$/);
    expect(focus?.get('box-shadow')).toBe('var(--focus-ring)');
  });

  it('lets segmented options wrap, keeps them pill-shaped, and leaves an unpicked segment clear on hover', () => {
    expect(props('.segmented-control')?.get('flex-wrap')).toBe('wrap');
    expect(props('.segmented-control')?.get('border-radius')).toBe('var(--radius-round)');
    expect(props('.segmented-btn')?.get('border-radius')).toBe('var(--radius-round)');
    expect(props('.segmented-btn:hover:not(.active)', '@media (hover: hover)')?.get('background')).toBe('none');
    const updateSegment = sheet('settings/system.css').find(rule => rule.selector === '.update-channel-segment')?.props;
    expect(updateSegment?.get('border-radius')).toBe('var(--radius-round)');
  });

  it('slides the active segmented pill on a scaled transition and falls back in forced colors', () => {
    expect(props('.segmented-control')?.get('position')).toBe('relative');
    expect(props('.segmented-control')?.get('isolation')).toBe('isolate');
    const pill = props('.segmented-control[data-segmented-ready]::before');
    expect(pill?.get('background')).toBe('var(--bg-secondary)');
    expect(pill?.get('border-radius')).toBe('var(--radius-round)');
    expect(pill?.get('pointer-events')).toBe('none');
    const animated = props('.segmented-control[data-segmented-animated]::before')?.get('transition') ?? '';
    expect(animated).toContain('transform var(--duration-normal)');
    expect(animated).toContain('width var(--duration-normal)');
    expect(animated).toContain('height var(--duration-normal)');
    expect(props('.segmented-control[data-segmented-ready] .segmented-btn.active')?.get('background')).toBe('transparent');
    const forced = '@media (forced-colors: active)';
    expect(props('.segmented-control[data-segmented-ready]::before', forced)?.get('display')).toBe('none');
    expect(props('.segmented-btn.active', forced)?.get('background')).toBe('SelectedItem');
  });

  it('stacks the opt-in vertical segmented variant with theme-aware corners, equal-width rows, touch targets and lifted active state', () => {
    const vertical = props('.segmented-control.segmented-control-vertical');
    expect(vertical?.get('display')).toBe('flex');
    expect(vertical?.get('flex-direction')).toBe('column');
    expect(vertical?.get('flex-wrap')).toBe('nowrap');
    expect(vertical?.get('align-items')).toBe('stretch');
    expect(vertical?.get('border-radius')).toBe('var(--radius-surface)');

    const pill = props('.segmented-control.segmented-control-vertical[data-segmented-ready]::before');
    expect(pill?.get('border-radius')).toBe('var(--radius-control)');
    expect(pill?.get('box-shadow')).toBe('var(--shadow-sm)');

    const btn = props('.segmented-control.segmented-control-vertical > .segmented-btn');
    expect(btn?.get('width')).toBe('100%');
    expect(btn?.get('min-height')).toBe('2.5rem');
    expect(btn?.get('border-radius')).toBe('var(--radius-control)');
    expect(btn?.get('justify-content')).toBe('flex-start');
    expect(btn?.get('text-align')).toBe('left');

    const coarseBtn = props('.segmented-control.segmented-control-vertical > .segmented-btn', '@media (pointer: coarse)');
    expect(coarseBtn?.get('min-height')).toBe('2.75rem');

    const fallbackActive = props('.segmented-control.segmented-control-vertical:not([data-segmented-ready]) > .segmented-btn.active:not(:focus-visible)');
    expect(fallbackActive?.get('box-shadow')).toBe('var(--shadow-sm)');
  });

  it('reserves the pill bar’s touch reach without pushing its sides past the container', () => {
    const coarse = '@media (pointer: coarse)';
    const slop = '--pill-bar-hit-slop';
    const bar = props(':where(.pill-bar)');
    const reach = props('.pill-bar', coarse)?.get(slop);
    expect(reach).toMatch(/^\d+(?:\.\d+)?rem$/);
    expect(parseFloat(reach ?? '')).toBeGreaterThan(0);
    expect(props('.pill-bar-btn::before', coarse)?.get('inset')).toBe(`calc(-1 * var(${slop})) 0`);
    expect(bar?.get('padding')).toBe(`calc(var(--focus-ring-width) + var(${slop}, 0rem)) var(--focus-ring-width)`);
    expect(bar?.get('margin-block')).toBe(`calc(-1 * (var(--focus-ring-width) + var(${slop}, 0rem)))`);
    expect([...bar?.keys() ?? []].filter(prop => prop.startsWith('margin'))).toEqual(['margin-block']);

    const storeBar = sheet('pages.css').find(rule => rule.selector === '.app-store-filter-pills')?.props;
    const padding = storeBar?.get('padding') ?? '';
    expect(padding.match(/var\(--pill-bar-hit-slop, 0rem\)/g)).toHaveLength(2);
    expect(storeBar?.get('margin')).toBe(`calc(-1 * var(${slop}, 0rem)) 0`);
  });

  it('distinguishes the picked dropdown option with a dot, not the keyboard focus fill', () => {
    const active = props('.dropdown-option.active');
    expect(active?.get('position')).toBe('relative');
    for (const prop of ['color', 'background', 'background-color']) expect(active?.has(prop)).toBe(false);
    expect(props('.dropdown-option.active::after')?.get('background')).toBe('var(--accent)');
    expect(props('.dropdown-option.focused')?.get('background')).toBe('var(--bg-tertiary)');
  });

  it('clips an overfull progress fill to its track', () => {
    expect(props('.progress-bar')?.get('overflow')).toBe('hidden');
  });

  it('fits tooltips to narrow app frames without relying on mobile.css', () => {
    expect(props('#tooltip', '@media (max-width: 600px)')?.get('max-width')).toMatch(/^calc\(100vw - .+\)$/);
  });

  it('puts an inset forced-colors outline around the active row rather than the scroll box', () => {
    expect(props('.control-list:focus')?.get('outline')).toBe('none');
    const active = props('.control-list:focus .control-item-active');
    expect(active?.get('outline')).toMatch(/solid transparent$/);
    expect(active?.get('outline-offset')).toMatch(/^-/);
  });

  it('keeps checked boxes and selected pills visible in forced colors', () => {
    const forced = '@media (forced-colors: active)';
    expect(props('input[type="checkbox"]')?.get('appearance')).toBe('none');
    expect(props('input[type="checkbox"]')?.get('width')).toMatch(/em$/);
    expect(props('input[type="checkbox"]::before', forced)?.get('background')).toBe('CanvasText');
    expect(props('input[type="checkbox"]:checked', forced)?.get('border-color')).toBe('Highlight');
    expect(props('input[type="checkbox"]:indeterminate', forced)?.get('border-color')).toBe('Highlight');
    for (const state of ['.active', '[aria-pressed="true"]', '[aria-selected="true"]']) {
      const picked = props(`.pill-bar-btn${state}`, forced);
      expect(picked?.get('forced-color-adjust')).toBe('none');
      expect(picked?.get('background')).toBe('SelectedItem');
      expect(picked?.get('color')).toBe('SelectedItemText');
    }
  });

  it('uses the background-color longhand so WebKit animates token changes on action buttons', () => {
    const button = props('.action-btn');
    expect(button?.get('background-color')).toBe('var(--accent-action)');
    expect(button?.get('transition')).toContain('background-color ');
    expect(button?.has('background')).toBe(false);
  });
});

describe('app-frame control defaults', () => {
  const iframe = cssRules(readFileSync(`${REPO_ROOT}/crates/lucidos-api/src/api/sdk_iframe.css`, 'utf8'));
  const buttonClasses = [
    '.action-btn', '.icon-btn', '.segmented-btn', '.pill-bar-btn', '.toggle-switch',
    '.accent-link', '.list-row-add-card', '.dropdown-trigger', '.dropdown-option',
    '.control-item', '.disclosure-trigger', '.search-field-clear', '.surface-back', '.surface-close',
  ];
  const coarse = '@media (pointer: coarse)';
  const tapTarget = 'var(--icon-tap-target)';

  it('keeps the native button face neutral, including on buttons with app-authored classes', () => {
    const native = iframe.find(rule => rule.selector === 'button' && !rule.atRules)?.props;
    const neutral = props('.action-btn.action-btn-secondary');
    for (const prop of ['background-color', 'border', 'padding', 'color']) {
      expect(neutral?.has(prop)).toBe(true);
      expect(native?.get(prop)).toBe(neutral?.get(prop));
    }
    expect(native?.get('border-radius')).toBe(props('.action-btn')?.get('border-radius'));
  });

  it('excludes every shared button face from the native fallback states and touch floor', () => {
    const shared = [...rules, ...sheet('global/surface.css')].flatMap(rule => selectorList(rule.selector));
    for (const cls of buttonClasses) expect(shared, cls).toContain(cls);
    for (const [suffix, media, declaration, value] of [
      [':focus-visible', '', 'box-shadow', 'var(--focus-ring)'],
      [':disabled', '', 'opacity', '0.4'],
      [':hover', '@media (hover: hover)', 'background-color', 'var(--bg-hover)'],
      ['', coarse, 'min-height', tapTarget],
    ]) {
      const rule = iframe.find(r => r.selector.startsWith('button:where(:not(') && r.selector.endsWith(`))${suffix}`) && r.atRules === media);
      expect(rule?.selector.match(/\.[\w-]+/g)?.sort()).toEqual([...buttonClasses].sort());
      expect(rule?.props.get(declaration)).toBe(value);
    }
  });

  it('keeps the search field focus ring and touch floors in the shared sheet', () => {
    expect(props(':root')?.get('--search-field-pad-x')).toBe('0.75rem');
    expect(props('.search-field')?.get('padding')).toBe('0 var(--search-field-pad-x)');
    expect(props('.search-field:focus-within')?.get('box-shadow')).toBe('var(--focus-ring)');
    expect(props('.disclosure-trigger')?.get('border')).toBe('none');
    expect(props('.disclosure-trigger:focus-visible')?.get('box-shadow')).toBe('var(--focus-ring)');
    const plainIcon = '.icon-btn:not(.header-icon, .row-icon, .inline-icon, .surface-close)';
    for (const selector of ['.action-btn', '.dropdown-trigger', plainIcon]) {
      expect(props(selector, coarse)?.get('min-height')).toBe(tapTarget);
    }
    expect(props(plainIcon, coarse)?.get('min-width')).toBe(tapTarget);
    const frameTokens = iframe.find(rule => rule.selector === ':root')?.props;
    const hostTokens = new Map(sheet('global/base.css').filter(rule => rule.selector === ':root')
      .flatMap(rule => [...rule.props]));
    for (const [token, value] of Object.entries({
      '--icon-tap-target': '2.25rem', '--disclosure-fade': '1.5rem',
      '--z-dropdown': '100', '--z-popover': '2220', '--z-modal': '2300',
    })) {
      expect(frameTokens?.get(token), token).toBe(value);
      const hostValue = hostTokens.get(token);
      const alias = /^var\((--[\w-]+)\)$/.exec(hostValue ?? '');
      expect(alias ? hostTokens.get(alias[1]) : hostValue, token).toBe(value);
    }
  });
});

describe('markdown tables stay inside their reading column', () => {
  it('contains horizontal scroll in the wrapper rather than the surrounding pane', () => {
    const wrapper = props('.markdown-content .table-scroll-wrapper');
    expect(wrapper?.get('overflow-x')).toBe('auto');
    expect(wrapper?.get('overscroll-behavior-x')).toBe('contain');
  });

  it('fits tables without a wrapper and preserves cell min-content widths and line length', () => {
    expect(props('.markdown-content table')?.get('width')).toBe('100%');
    for (const cell of ['th', 'td']) {
      const style = props(`.markdown-content ${cell}`);
      expect(style?.get('word-break')).toBe('normal');
      expect(style?.get('overflow-wrap')).toBe('break-word');
      expect(style?.get('max-width')).toMatch(/^\d+ch$/);
      expect(style?.get('vertical-align')).toBe('top');

      for (const inline of ['a', 'code']) {
        const inlineStyle = props(`.markdown-content ${cell} ${inline}`);
        expect(inlineStyle?.get('word-break')).toBe('normal');
        expect(inlineStyle?.get('overflow-wrap')).toBe('break-word');
      }
    }
    const stackedTd = rules.find(
      rule => rule.atRules === '@media (max-width: 768px)' && rule.selector === '.markdown-content table[data-stack] td',
    )?.props;
    expect(stackedTd?.get('max-width')).toBe('none');
  });
});
