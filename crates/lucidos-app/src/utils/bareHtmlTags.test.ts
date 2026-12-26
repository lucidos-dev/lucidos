// @vitest-environment jsdom

import { describe, it, expect } from 'vitest';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { fileURLToPath } from 'node:url';
// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { dirname, resolve } from 'node:path';
import { lexMarkdown, renderMarkdown, renderMarkdownInline } from './markdownEngine';
import { renderDiffMarked } from '../components/files/RenderedDiff';

const render = (md: string) => renderMarkdown(md, { cache: false });

function shown(html: string): HTMLElement {
  const el = document.createElement('div');
  el.innerHTML = html;
  return el;
}

describe('a tag named in prose', () => {
  it('a bare <h1> in a sentence stays in the sentence', () => {
    const el = shown(render('Implement that one <h1> text replacement in index.html now. Keep the diff small.\n\nThen stop.'));
    expect(el.querySelector('h1')).toBeNull();
    expect([...el.querySelectorAll('p')].map((p) => p.textContent)).toEqual([
      'Implement that one <h1> text replacement in index.html now. Keep the diff small.',
      'Then stop.',
    ]);
  });

  it.each([
    'Run lucidos changes apply <sha> and stop.',
    'It returns Vec<String> here.',
    'Pass <message-id> or <thread_id> next.',
    'Wrap it in <b> or <span class="x"> please.',
    'Change <h1>WEEKLY SYNC TOTAL</h1> to a question.',
    'Drop the stray </div> there.',
    'Add an <img> under the <hr> line.',
    'Use a self-closed <div/> here.',
    'Set the <title>Weekly</title> tag.',
    'Compare <code> with a < b and c > d.',
    'Put the <svg> beside the <path> element.',
  ])('shows every word of: %s', (md) => {
    const el = shown(render(md));
    expect(el.textContent?.trim()).toBe(md);
    expect(el.querySelectorAll('p').length).toBe(1);
    expect(el.querySelectorAll('p *').length).toBe(0);
  });

  it.each(['<h1>', '<details>', '<div>'])('a line that starts with a bare %s is ordinary markdown', (tag) => {
    const el = shown(render(`${tag} is **wrong** here:\n- one\n- two\n\nNext.`));
    expect(el.querySelector('p')?.textContent).toBe(`${tag} is wrong here:`);
    expect(el.querySelector('strong')?.textContent).toBe('wrong');
    expect(el.querySelectorAll('ul > li').length).toBe(2);
    expect(el.lastElementChild?.textContent).toBe('Next.');
  });

  it('one bare tag does not reach into the next paragraph, item or cell', () => {
    expect(shown(render('Open <b> here.\n\nClose </b> there.')).querySelector('b')).toBeNull();
    expect(shown(render('- open <b> here\n- close </b> there')).querySelector('b')).toBeNull();
    const cells = shown(render('| a | b |\n|---|---|\n| <h1> | </h1> |'));
    expect([...cells.querySelectorAll('td')].map((td) => td.textContent)).toEqual(['<h1>', '</h1>']);
  });

  it('a name inside a wrapper, a list or a quote closes nothing outside it', () => {
    const wrapped = shown(render('<div align="center">\n\nUse <option> here\n\n- Drop the </div> there\n- x\n\n</div>'));
    expect(wrapped.querySelector('div > p')?.textContent).toBe('Use <option> here');
    expect(wrapped.querySelector('div li')?.textContent).toBe('Drop the </div> there');
    expect(wrapped.querySelectorAll('div li').length).toBe(2);
  });

  it.each([
    ['<h1> See <https://example.com/a>', 'https://example.com/a'],
    ['<h1> Ask:\n<me@example.com>', 'mailto:me@example.com'],
    ['<h1> Ask <hr@example.com>', 'mailto:hr@example.com'],
  ])('leaves the address in %j a link', (md, href) => {
    const el = shown(render(md));
    expect(el.querySelector('h1')).toBeNull();
    expect(el.querySelector('a')?.getAttribute('href')).toBe(href);
  });

  it.each(['hr', 'b', 'copy', 'hr/team'])('the address <%s@example.com> inside a wrapper stays readable', (user) => {
    const el = shown(render(`<div>\nAsk <${user}@example.com> now\n</div>`));
    expect(el.querySelector('div')?.textContent?.trim()).toBe(`Ask <${user}@example.com> now`);
    expect(el.querySelector('hr')).toBeNull();
  });

  it.each(['- </div>\n- x', '- x\n- </div>', '- x\n\n  y\n- </div>\n- z'])('an item of %j does not end the wrapper', (list) => {
    const el = shown(render(`<div>\n\n${list}\n\n</div>\n\nAfter.`));
    expect(el.querySelector('div > ul')?.textContent).toContain('</div>');
    expect(el.lastElementChild?.textContent).toBe('After.');
    expect(el.textContent?.match(/<\/div>/g)?.length).toBe(1);
  });

  it('code after a bare block tag keeps its exact text', () => {
    const el = shown(render('<h1> is a heading:\n```html\n<h1>\n<p>\n```'));
    expect(el.querySelector('p')?.textContent).toBe('<h1> is a heading:');
    expect(el.querySelector('pre code')?.textContent?.trim()).toBe('<h1>\n<p>');
    expect(shown(render('<h1> then `a\n<h1>` ends')).querySelector('code')?.textContent).toBe('a <h1>');
  });

  it('a placeholder alone on its line is shown', () => {
    expect(shown(render('<thread_id>')).textContent?.trim()).toBe('<thread_id>');
  });

  it('an option label shows the tag it names', () => {
    expect(renderMarkdownInline('Keep the <h1> text')).toBe('Keep the &lt;h1&gt; text');
  });

  it('a rendered diff shows it too, one block at a time', () => {
    const el = shown(renderDiffMarked('One <h1> here.\n\nNext.\n', [{ start: 1, end: 1 }]));
    expect(el.querySelector('h1')).toBeNull();
    expect(el.textContent).toContain('One <h1> here.');
  });

  it.each([
    ['bare block tags', '<h1>\n'.repeat(3000)],
    ['unclosed list items', `<ul>\n${'<li>x\n'.repeat(20000)}</ul>`],
  ])('settles a long run of %s quickly', (_name, md) => {
    const start = performance.now();
    lexMarkdown(md);
    expect(performance.now() - start).toBeLessThan(3000);
  });
});

describe('authored HTML still works', () => {
  it('inline, when it is closed', () => {
    const el = shown(render(
      'Press <kbd>Esc</kbd>, H<sub>2</sub>O<br>two <b>bold <i>both</i></b> <img src="https://x.test/a.png">',
    ));
    for (const tag of ['kbd', 'sub', 'br', 'b > i', 'img']) expect(el.querySelector(tag), tag).not.toBeNull();
    expect(el.textContent).not.toContain('<');
  });

  it('as blocks, across blank lines', () => {
    const el = shown(render(
      '<details>\n<summary>Log</summary>\n\n**inside**\n\n</details>\n\n<div align="center">\n\ntext\n</div>\n\n<h3 id="x">Head</h3>',
    ));
    expect(el.querySelector('details > summary')?.textContent).toBe('Log');
    expect(el.querySelector('details strong')?.textContent).toBe('inside');
    expect(el.querySelector('div[align]')?.textContent?.trim()).toBe('text');
    expect(el.querySelector('h3')?.textContent).toBe('Head');
    expect(el.textContent).not.toContain('<');
  });

  it.each([
    '- a\n- b', '1. a\n2. b', '- a\n  - b', '> a\n> b', '- a\n- <div>b</div>',
  ])('as a collapsible that ends right after %j', (body) => {
    const el = shown(render(`<details>\n<summary>Log</summary>\n\n${body}\n</details>\n\nAfter.`));
    expect(el.querySelector('details > summary')?.textContent).toBe('Log');
    expect(el.querySelector('details')?.textContent).toContain('b');
    expect(el.querySelector('details')?.textContent).not.toContain('After.');
    expect(el.textContent).not.toContain('<');
  });

  it('with a slash at the end of an unquoted address', () => {
    const link = shown(render('<a href=/guide/>Guide</a>')).querySelector('a');
    expect(link?.getAttribute('href')).toBe('/guide/');
    expect(link?.textContent).toBe('Guide');
  });

  it('with the end tags HTML makes optional, and as a list in a table cell', () => {
    expect(shown(render('<ul>\n<li>a\n<li>b\n</ul>')).querySelectorAll('ul > li').length).toBe(2);
    const paragraphs = shown(render('<p align="center">First<p>Second</p>'));
    expect([...paragraphs.querySelectorAll('p')].map((p) => p.textContent)).toEqual(['First', 'Second']);
    const cell = shown(render('| a | b |\n|---|---|\n| Do:<ul><li>x</li></ul> | y |'));
    expect(cell.querySelector('td ul > li')?.textContent).toBe('x');
  });

  it('as an SVG drawing and an empty anchor', () => {
    const svg = shown(render('<svg viewBox="0 0 1 1"><path d="M0 0"/><g><title>t</title></g></svg>'));
    expect(svg.querySelector('svg > path')).not.toBeNull();
    expect(svg.querySelector('svg > g > title')).not.toBeNull();
    const anchor = shown(render('<a name="top"/>After **it**'));
    expect(anchor.querySelector('a')?.textContent).toBe('');
    expect(anchor.textContent?.trim()).toBe('After it');
  });

  it('hides a copy block marker that is still streaming', () => {
    expect(shown(render('Send this: <copy>hello')).textContent?.trim()).toBe('Send this: hello');
  });
});

describe('the element lists of the plain-text converter in the engine', () => {
  const source: string = readFileSync(
    resolve(dirname(fileURLToPath(import.meta.url)), '../../../lucidos-events/src/core/html_tags.rs'), 'utf8',
  );
  const listed = (constant: string): string[] => {
    const body = new RegExp(`const ${constant}: &str =\\s*"([^"]+)"`).exec(source)?.[1] ?? '';
    return body.split(/[\\\s]+/).filter(Boolean);
  };
  const paragraphHolds = (name: string) => {
    const el = document.createElement('div');
    el.innerHTML = `<p><${name}>`;
    return el.querySelector(name)?.parentElement?.tagName === 'P';
  };
  const isVoid = (name: string) => !document.createElement(name).outerHTML.includes('</');
  const isReal = (name: string) => !(document.createElement(name) instanceof HTMLUnknownElement);
  const documentMetadata = ['style', 'title'];
  const foreignRoots = listed('FOREIGN_ROOTS');

  it('agree with an HTML parser', () => {
    const inline = listed('FITS_IN_PARAGRAPH');
    const block = listed('ENDS_PARAGRAPH');
    expect(inline.length).toBeGreaterThan(50);
    expect(block.length).toBeGreaterThan(50);
    expect(inline.filter((name) => !paragraphHolds(name))).toEqual([]);
    expect(block.filter(paragraphHolds)).toEqual(documentMetadata);
    expect([...inline, ...block].filter((name) => !isReal(name) && !foreignRoots.includes(name))).toEqual([]);
    expect([...inline, ...block].filter(isVoid).sort()).toEqual(listed('VOID').sort());
  });
});
