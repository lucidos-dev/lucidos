import { expect, it } from 'vitest';
import postcss from 'postcss';
import { cssRules, readStyleSheet, selectorList } from './css-rule-helpers';

const rules = (file: string) => cssRules(readStyleSheet(file));

function baseRule(file: string, selector: string) {
  const rule = rules(file).find(r => !r.atRules && selectorList(r.selector).includes(selector));
  if (!rule) throw new Error(`${file}: missing base rule for ${selector}`);
  return rule;
}

function imports(file: string): string[] {
  const imported: string[] = [];
  postcss.parse(readStyleSheet(file)).walkAtRules('import', rule => {
    imported.push(rule.params.replace(/^['"]\.\//, '').replace(/['"]$/, ''));
  });
  return imported;
}

it('imports shared styles before host refinements and lets text inputs replace the dropdown focus ring', () => {
  const order = imports('global.css');
  const shared = order.indexOf('global/shared-components.css');
  const host = order.indexOf('global/host-components.css');
  expect(order.indexOf('global/base.css')).toBeGreaterThanOrEqual(0);
  expect(shared).toBeGreaterThan(order.indexOf('global/base.css'));
  expect(host).toBeGreaterThan(shared);
  expect(order.indexOf('global/text-input.css')).toBeGreaterThan(host);
});

it('loads the shared surface before the anchored surface and host refinements', () => {
  const order = imports('global.css');
  const surface = order.indexOf('global/surface.css');
  const anchored = order.indexOf('global/anchored-popover.css');
  expect(surface).toBeGreaterThanOrEqual(0);
  expect(anchored).toBeGreaterThan(surface);
  expect(order.indexOf('global/host-components.css')).toBeGreaterThan(anchored);
});

it.each([
  ['chat/todo-list.css', '.todo-panel'],
  ['chat/waiting-indicator.css', '.waiting-panel'],
])('%s bounds both popover widths by the available fit', (file, selector) => {
  const { props } = baseRule(file, selector);
  for (const bound of ['min-width', 'max-width']) {
    expect(props.get(bound)).toMatch(/^min\(.+, var\(--anchored-popover-fit\)\)$/);
  }
});

it('strikes through todo text without marking the status glyph or tag', () => {
  const file = 'chat/todo-list.css';
  const marked = rules(file).filter(r => r.props.get('text-decoration')?.includes('line-through'));
  expect(marked.map(r => r.selector)).toEqual([
    '.todo-panel-row[data-status="completed"] .todo-panel-text',
    '.todo-panel-row[data-status="abandoned"] .todo-panel-text',
  ]);
  expect(marked[0].props.get('text-decoration-style') ?? 'solid').toBe('solid');
  expect(marked[1].props.get('text-decoration-style')).toBe('dashed');
});

it('preserves tile order instead of backfilling gaps in the dashboard grid', () => {
  const grids = rules('panels/dashboard.css').filter(r => selectorList(r.selector).includes('.dashboard-grid'));
  expect(grids.some(r => r.props.get('display') === 'grid')).toBe(true);
  for (const { props } of grids) {
    expect(props.get('grid-auto-flow') ?? 'row').toBe('row');
    expect(props.get('grid') ?? '').not.toMatch(/auto-flow|dense/);
  }
});

it('keeps disk categories distinct and memory importance on its ordered ramp', () => {
  const values = (file: string, prop: string, selectors: string[]) => selectors.map(s => baseRule(file, s).props.get(prop));
  const disk = values('settings/disk-usage.css', 'background', Array.from({ length: 6 }, (_, i) => `.disk-usage-segment-c${i}`));
  expect(disk[2]).toBe('var(--accent-yellow)');
  expect(disk.every(Boolean)).toBe(true);
  expect(new Set(disk).size).toBe(6);
  expect(values('settings/memory-inspector.css', 'background-color', ['low', 'medium', 'high', 'critical']
    .map(level => `.memory-importance-segment.${level}`))).toEqual([
    'var(--text-muted)', 'var(--accent)', 'var(--accent-orange)', 'var(--accent-red)',
  ]);
});

it('sizes disk usage slices by bytes alone, so many worktrees cannot push free space out of the bar', () => {
  const slices = rules('settings/disk-usage.css').filter(r => r.selector.includes('.disk-usage-segment'));
  expect(slices.length).toBeGreaterThan(0);
  for (const { props } of slices) {
    for (const floor of ['min-width', 'width', 'flex', 'flex-basis', 'padding', 'margin', 'border']) {
      expect(props.has(floor), floor).toBe(false);
    }
  }
});

it('keeps the URL copy hit target at the start of its grid cell, without stretching', () => {
  expect(baseRule('settings/system.css', '.system-api-url').props.get('justify-self')).toBe('start');
});

it('reserves the UI scale slider gesture for the slider itself', () => {
  expect(baseRule('settings/ui-scale-modal.css', '.scale-modal-slider').props.get('touch-action')).toBe('none');
});

it('applies the step context size after the font reset', () => {
  const { props } = baseRule('steps.css', '.inline-step .step-context');
  expect(props.get('font')).toBe('inherit');
  expect(props.get('font-size')).toContain('--step-context-scale');
  expect([...props.keys()].indexOf('font')).toBeLessThan([...props.keys()].indexOf('font-size'));
});

it('lets wrapped file paths override the one-line file name', () => {
  const sheet = rules('components.css');
  const name = baseRule('components.css', '.file-name');
  const path = baseRule('components.css', '.file-path');
  expect(sheet.indexOf(path)).toBeGreaterThan(sheet.indexOf(name));
  expect(path.props.get('white-space')).toBe('normal');
  expect(path.props.get('overflow-wrap')).toBe('anywhere');
});

it('takes hidden image chrome out of hit testing without waiting for the fade', () => {
  const file = 'components.css';
  const controls = ['.image-popup-close', '.image-popup-copy', '.floating-mobile-close',
    '.image-popup-nav', '.image-popup-counter', '.image-popup-zoom'];
  for (const selector of controls) {
    const hidden = baseRule(file, `.image-popup-content.chrome-hidden ${selector}`);
    expect(hidden.props.get('pointer-events')).toBe('none');
    expect(hidden.props.get('opacity')).toBe('0');
    const transitions = rules(file).filter(rule => selectorList(rule.selector).some(s => s.endsWith(selector)))
      .flatMap(({ props }) => [props.get('transition'), props.get('transition-property')]);
    for (const transition of transitions) expect(transition ?? '').not.toMatch(/\b(pointer-events|all)\b/);
  }
});

it('excludes the selected and highlighted drawer rows from ordinary hover paint', () => {
  const hover = rules('drawer.css').filter(r => r.atRules === '@media (hover: hover)' &&
    r.selector.startsWith('.thread-drawer .list-row.thread-row') && r.selector.endsWith(':hover'));
  expect(hover).toHaveLength(1);
  expect(hover[0].selector).toContain(':not(.thread-row-focused):not(.thread-row-highlighted)');
});

it('pauses even shorthand animations on offscreen panes and their generated boxes', () => {
  const pausedSelectors: string[] = [];
  postcss.parse(readStyleSheet('mobile.css')).walkDecls('animation-play-state', declaration => {
    if (declaration.value === 'paused' && declaration.important && declaration.parent?.type === 'rule') {
      pausedSelectors.push(...selectorList(declaration.parent.selector));
    }
  });
  for (const suffix of ['', '::before', '::after']) {
    expect(pausedSelectors).toContain(`.mobile-swipe-pane[data-offscreen] *${suffix}`);
  }
});

it('does not animate read notification text opacity', () => {
  const transition = baseRule('panels/content.css', '.notification-row').props.get('transition');
  expect(transition).toMatch(/^background-color\s/);
  expect(transition).not.toMatch(/\b(opacity|all)\b/);
});

it('does not let the prompt fade intercept the last turn’s controls', () => {
  expect(baseRule('panels/content.css', '.prompt-area::before').props.get('pointer-events')).toBe('none');
});

it('keeps live ingress and refusal banners on the error tint', () => {
  for (const selector of ['.ingress-banner', '.refusal-banner']) {
    const backgrounds = rules('panels/shell.css').filter(r => selectorList(r.selector).includes(selector))
      .flatMap(r => r.props.get('background') ?? []);
    expect(backgrounds).toHaveLength(1);
    expect(backgrounds[0]).toContain('var(--accent-red)');
  }
});

it('keeps .list-row-name block-level so overflow: hidden clips even on inline spans', () => {
  const rowName = baseRule('global/shared-components.css', '.list-row-name');
  expect(rowName.props.get('display')).toBe('block');
  expect(rowName.props.get('overflow')).toBe('hidden');
  expect(rowName.props.get('text-overflow')).toBe('ellipsis');
});

it('wraps .install-row-name so long titles and the live badge never overflow narrow panels', () => {
  const installName = baseRule('settings/system.css', '.install-row-name');
  expect(installName.props.get('display')).toBe('flex');
  expect(installName.props.get('flex-wrap')).toBe('wrap');
  expect(installName.props.get('white-space')).toBe('normal');
  expect(installName.props.get('overflow-wrap')).toBe('anywhere');

  const installLive = baseRule('settings/system.css', '.install-live');
  expect(installLive.props.get('white-space')).not.toBe('nowrap');
  expect(installLive.props.get('max-width')).toBe('100%');
});
