import { describe, it, expect, vi } from 'vitest';
import { Terminal, type ILink, type ILinkProvider } from '@xterm/xterm';
import { hyperlinkId, hyperlinkTarget, installHyperlinks, labelShowsTarget, type OpenHyperlink } from './hyperlinks';

const COLS = 20;
const URL_TEXT = 'https://example.com/authorize?state=abcdefghijklmnop';

function setup() {
  const term = new Terminal({ cols: COLS, rows: 10, allowProposedApi: true });
  let provider: ILinkProvider | undefined;
  const register = term.registerLinkProvider.bind(term);
  vi.spyOn(term, 'registerLinkProvider').mockImplementation((p) => {
    provider = p;
    return register(p);
  });
  const open = vi.fn<OpenHyperlink>();
  installHyperlinks(term, open);
  const write = (data: string) => new Promise<void>((resolve) => term.write(data, resolve));
  const linksAt = (y: number) =>
    new Promise<ILink[] | undefined>((resolve) => provider!.provideLinks(y, resolve));
  return { term, open, write, linksAt };
}

const hyperlink = (uri: string, text: string) => `\x1b]8;;${uri}\x07${text}\x1b]8;;\x07`;
const hyperlinkWith = (params: string, uri: string, text: string) => `\x1b]8;${params};${uri}\x1b\\${text}\x1b]8;;\x1b\\`;

describe('hyperlinkId', () => {
  it('reads the id parameter from OSC 8 metadata', () => {
    expect(hyperlinkId('id=42;https://a.test/')).toBe('42');
    expect(hyperlinkId('foo=1:id=abc:bar=2;https://a.test/')).toBe('abc');
    expect(hyperlinkId(';https://a.test/')).toBe('');
    expect(hyperlinkId('id=;https://a.test/')).toBe('');
    expect(hyperlinkId('https://a.test/')).toBe('');
  });
});

describe('hyperlinkTarget', () => {
  it('keeps semicolons inside the uri', () => {
    expect(hyperlinkTarget('id=1;https://a.test/?x=1;y=2')).toBe('https://a.test/?x=1;y=2');
  });
});

describe('labelShowsTarget', () => {
  it('is true only when the visible text is the uri', () => {
    expect(labelShowsTarget(` ${URL_TEXT} `, URL_TEXT)).toBe(true);
    expect(labelShowsTarget('https://github.com/login', 'https://evil.test/')).toBe(false);
  });
});

describe('installHyperlinks', () => {
  it('gives every row of a wrapped hyperlink one link spanning all its rows', async () => {
    const { write, linksAt, open } = setup();
    await write(`  ${hyperlink(URL_TEXT, URL_TEXT)}\r\n`);
    const rows = Math.ceil((URL_TEXT.length + 2) / COLS);
    const expected = {
      start: { x: 3, y: 1 },
      end: { x: (URL_TEXT.length + 2) % COLS, y: rows },
    };
    for (let y = 1; y <= rows; y++) {
      const links = await linksAt(y);
      expect(links).toHaveLength(1);
      expect(links![0].range).toEqual(expected);
      expect(links![0].text).toBe(URL_TEXT);
    }
    expect(await linksAt(rows + 1)).toBeUndefined();

    (await linksAt(2))![0].activate({} as MouseEvent, URL_TEXT);
    expect(open).toHaveBeenCalledWith(URL_TEXT, URL_TEXT);
  });

  it('starts on the next row when the link opens at a pending wrap', async () => {
    const { write, linksAt } = setup();
    await write(`${'x'.repeat(COLS)}${hyperlink('https://a.test/', 'link')}`);
    expect(await linksAt(1)).toBeUndefined();
    expect((await linksAt(2))![0].range).toEqual({ start: { x: 1, y: 2 }, end: { x: 4, y: 2 } });
  });

  it('drops a link once its text is overwritten', async () => {
    const { write, linksAt } = setup();
    await write(hyperlink('https://a.test/', 'link'));
    await write('\rnope');
    expect(await linksAt(1)).toBeUndefined();
  });

  it('replaces a link redrawn in the same place', async () => {
    const { write, linksAt } = setup();
    await write(hyperlink('https://a.test/', 'link'));
    await write(`\r${hyperlink('https://a.test/', 'link')}`);
    expect(await linksAt(1)).toHaveLength(1);
  });

  it('ignores a uri that is not http or https', async () => {
    const { write, linksAt } = setup();
    await write(hyperlink('file:///etc/passwd', 'file'));
    expect(await linksAt(1)).toBeUndefined();
  });

  it('passes the visible text to the opener', async () => {
    const { write, linksAt, open } = setup();
    await write(hyperlink('https://evil.test/', 'github.com'));
    (await linksAt(1))![0].activate({} as MouseEvent, 'https://evil.test/');
    expect(open).toHaveBeenCalledWith('https://evil.test/', 'github.com');
  });

  it('keeps a wrapped link through a resize either way', async () => {
    const { term, write, linksAt } = setup();
    await write(`  ${hyperlink(URL_TEXT, URL_TEXT)}\r\n`);
    for (const cols of [30, 12, 80]) {
      term.resize(cols, 10);
      const rows = Math.ceil((URL_TEXT.length + 2) / cols);
      const links = await linksAt(rows);
      expect(links, `${cols} columns`).toHaveLength(1);
      expect(links![0].range).toEqual({
        start: { x: 3, y: 1 },
        end: { x: ((URL_TEXT.length + 1) % cols) + 1, y: rows },
      });
    }
  });

  it('keeps a link through a resize when a wide character wrapped early', async () => {
    const { term, write, linksAt } = setup();
    const lead = `${'x'.repeat(COLS - 1)}你`;
    await write(`${lead}${hyperlink(URL_TEXT, URL_TEXT)}\r\n`);
    expect((await linksAt(2))![0].range.start).toEqual({ x: 3, y: 2 });
    const cols = 30;
    term.resize(cols, 10);
    const startCell = COLS + 1;
    const lastCell = startCell + URL_TEXT.length - 1;
    expect((await linksAt(1))![0].range).toEqual({
      start: { x: (startCell % cols) + 1, y: Math.floor(startCell / cols) + 1 },
      end: { x: (lastCell % cols) + 1, y: Math.floor(lastCell / cols) + 1 },
    });
  });

  it('keeps a link on the cursor line, which a resize does not reflow', async () => {
    const { term, write, linksAt } = setup();
    await write(`${'x'.repeat(COLS + 2)}${hyperlink('https://a.test/', 'link')}`);
    for (const cols of [30, 10, 20]) {
      term.resize(cols, 10);
      expect((await linksAt(2))?.[0].range, `${cols} columns`).toEqual({
        start: { x: 3, y: 2 },
        end: { x: 6, y: 2 },
      });
    }
  });

  it('keeps a link to the buffer it was drawn in', async () => {
    const { write, linksAt } = setup();
    await write(hyperlink('https://a.test/', 'link'));
    await write('\x1b[?1049h\x1b[Hlink');
    expect(await linksAt(1)).toBeUndefined();
    await write(`\x1b[H${hyperlink('https://b.test/', 'link')}`);
    expect((await linksAt(1))![0].text).toBe('https://b.test/');
    await write('\x1b[?1049l');
    expect((await linksAt(1))![0].text).toBe('https://a.test/');
  });

  it('ignores a hyperlink with no text', async () => {
    const { write, linksAt } = setup();
    await write(`abc${hyperlink('https://a.test/', '')}def`);
    expect(await linksAt(1)).toBeUndefined();
  });

  it('merges a URL wrapped across padded rows as separate OSC 8 links without merging the next link', async () => {
    const { write, linksAt, open } = setup();
    const parts = [URL_TEXT.slice(0, 18), URL_TEXT.slice(18, 36), URL_TEXT.slice(36)];
    for (const part of parts) {
      await write(` ${hyperlinkWith('', URL_TEXT, part)}\r\n`);
    }
    await write(` ${hyperlinkWith('', URL_TEXT, 'Click to open')}\r\n`);

    const expected = {
      start: { x: 2, y: 1 },
      end: { x: 1 + parts[2].length, y: 3 },
    };
    for (let y = 1; y <= 3; y++) {
      const links = await linksAt(y);
      expect(links, `row ${y}`).toHaveLength(1);
      expect(links![0].range).toEqual(expected);
      expect(links![0].text).toBe(URL_TEXT);
    }

    (await linksAt(2))![0].activate({} as MouseEvent, URL_TEXT);
    expect(open).toHaveBeenCalledWith(URL_TEXT, URL_TEXT);

    const hintLinks = await linksAt(4);
    expect(hintLinks).toHaveLength(1);
    expect(hintLinks![0].range).toEqual({ start: { x: 2, y: 4 }, end: { x: 14, y: 4 } });
    hintLinks![0].activate({} as MouseEvent, URL_TEXT);
    expect(open).toHaveBeenLastCalledWith(URL_TEXT, 'Click to open');
  });

  it('merges consecutive rows sharing an OSC 8 id and keeps non-consecutive rows separate', async () => {
    const { write, linksAt, open } = setup();
    await write(` ${hyperlinkWith('id=login', 'https://a.test/', 'Open login')}\r\n`);
    await write(` ${hyperlinkWith('id=login', 'https://a.test/', 'page here')}\r\n`);
    await write(' unrelated\r\n');
    await write(` ${hyperlinkWith('id=login', 'https://a.test/', 'again')}\r\n`);

    const expected = { start: { x: 2, y: 1 }, end: { x: 10, y: 2 } };
    expect((await linksAt(1))![0].range).toEqual(expected);
    expect((await linksAt(2))![0].range).toEqual(expected);
    (await linksAt(1))![0].activate({} as MouseEvent, 'https://a.test/');
    expect(open).toHaveBeenCalledWith('https://a.test/', 'Open login page here');

    expect(await linksAt(3)).toBeUndefined();
    expect((await linksAt(4))![0].range).toEqual({ start: { x: 2, y: 4 }, end: { x: 6, y: 4 } });
  });

  it('keeps identical complete URLs on consecutive rows separate', async () => {
    const { write, linksAt } = setup();
    await write(`${hyperlink('https://a.test/', 'https://a.test/')}\r\n`);
    await write(`${hyperlink('https://a.test/', 'https://a.test/')}\r\n`);

    expect((await linksAt(1))![0].range).toEqual({ start: { x: 1, y: 1 }, end: { x: 15, y: 1 } });
    expect((await linksAt(2))![0].range).toEqual({ start: { x: 1, y: 2 }, end: { x: 15, y: 2 } });
  });

  it('stops merging across a middle row once that row is overwritten', async () => {
    const { write, linksAt } = setup();
    const parts = [URL_TEXT.slice(0, 18), URL_TEXT.slice(18, 36), URL_TEXT.slice(36)];
    for (const part of parts) {
      await write(` ${hyperlinkWith('', URL_TEXT, part)}\r\n`);
    }
    await write('\x1b[2;1H overwritten     ');

    expect((await linksAt(1))![0].range).toEqual({ start: { x: 2, y: 1 }, end: { x: 19, y: 1 } });
    expect(await linksAt(2)).toBeUndefined();
    expect((await linksAt(3))![0].range).toEqual({ start: { x: 2, y: 3 }, end: { x: 1 + parts[2].length, y: 3 } });
  });

  it('does not merge across non-whitespace text between consecutive rows', async () => {
    const { write, linksAt } = setup();
    const first = URL_TEXT.slice(0, 12);
    const second = URL_TEXT.slice(12, 24);
    await write(`${hyperlinkWith('', URL_TEXT, first)} ok\r\n`);
    await write(`${hyperlinkWith('', URL_TEXT, second)}\r\n`);

    expect((await linksAt(1))![0].range).toEqual({ start: { x: 1, y: 1 }, end: { x: 12, y: 1 } });
    expect((await linksAt(2))![0].range).toEqual({ start: { x: 1, y: 2 }, end: { x: 12, y: 2 } });
  });

  it('does not merge a whitespace-only link into a following URL', async () => {
    const { write, linksAt } = setup();
    await write(`${hyperlink('https://a.test/', '   ')}\r\n`);
    await write(`${hyperlink('https://a.test/', 'https://a.test/')}\r\n`);

    expect((await linksAt(1))![0].range).toEqual({ start: { x: 1, y: 1 }, end: { x: 3, y: 1 } });
    expect((await linksAt(2))![0].range).toEqual({ start: { x: 1, y: 2 }, end: { x: 15, y: 2 } });
  });

  it('detects a plain-text URL alone on one line', async () => {
    const { write, linksAt, open } = setup();
    await write('https://a.test/\r\n');
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].range).toEqual({ start: { x: 1, y: 1 }, end: { x: 15, y: 1 } });
    expect(links![0].text).toBe('https://a.test/');
    links![0].activate({} as MouseEvent, 'https://a.test/');
    expect(open).toHaveBeenCalledWith('https://a.test/', 'https://a.test/');
  });

  it('detects a plain-text URL as part of a line and multiple URLs on one line', async () => {
    const { term, write, linksAt } = setup();
    term.resize(80, 10);
    const pairUrl = 'https://cloud.lucidos.dev/~/#pair=ldp_abc123';
    await write(`Open ${pairUrl} on the device\r\n`);
    const single = await linksAt(1);
    expect(single).toHaveLength(1);
    expect(single![0].text).toBe(pairUrl);
    expect(single![0].range).toEqual({
      start: { x: 6, y: 1 },
      end: { x: 5 + pairUrl.length, y: 1 },
    });

    await write('See http://a.test/1 and https://b.test/2 now\r\n');
    const two = await linksAt(2);
    expect(two).toHaveLength(2);
    expect(two!.map((l) => l.text)).toEqual(['http://a.test/1', 'https://b.test/2']);
    expect(two![0].range).toEqual({ start: { x: 5, y: 2 }, end: { x: 19, y: 2 } });
    expect(two![1].range).toEqual({ start: { x: 25, y: 2 }, end: { x: 40, y: 2 } });
  });

  it('detects a plain-text URL wrapped across multiple rows inside a longer line', async () => {
    const { write, linksAt, open } = setup();
    await write(`Open ${URL_TEXT} on the device\r\n`);
    const startOffset = 5;
    const endOffset = startOffset + URL_TEXT.length - 1;
    const expected = {
      start: { x: (startOffset % COLS) + 1, y: Math.floor(startOffset / COLS) + 1 },
      end: { x: (endOffset % COLS) + 1, y: Math.floor(endOffset / COLS) + 1 },
    };
    for (let y = expected.start.y; y <= expected.end.y; y++) {
      const links = await linksAt(y);
      expect(links, `row ${y}`).toHaveLength(1);
      expect(links![0].range).toEqual(expected);
      expect(links![0].text).toBe(URL_TEXT);
    }
    expect(await linksAt(expected.end.y + 1)).toBeUndefined();

    (await linksAt(expected.end.y))![0].activate({} as MouseEvent, URL_TEXT);
    expect(open).toHaveBeenCalledWith(URL_TEXT, URL_TEXT);
  });

  it('tracks a plain-text URL through terminal resize reflow', async () => {
    const { term, write, linksAt } = setup();
    await write(`  ${URL_TEXT}\r\n`);
    for (const cols of [30, 12, 80]) {
      term.resize(cols, 10);
      const rows = Math.ceil((URL_TEXT.length + 2) / cols);
      const links = await linksAt(rows);
      expect(links, `${cols} columns`).toHaveLength(1);
      expect(links![0].text).toBe(URL_TEXT);
      expect(links![0].range).toEqual({
        start: { x: 3, y: 1 },
        end: { x: ((URL_TEXT.length + 1) % cols) + 1, y: rows },
      });
    }
  });

  it('maps plain-text URL columns accurately around wide characters and wrapped padding', async () => {
    const { term, write, linksAt } = setup();
    const lead = `${'x'.repeat(COLS - 1)}你`;
    await write(`${lead}${URL_TEXT}\r\n`);
    const links = await linksAt(2);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe(URL_TEXT);
    expect(links![0].range.start).toEqual({ x: 3, y: 2 });

    const cols = 30;
    term.resize(cols, 10);
    const startCell = COLS + 1;
    const lastCell = startCell + URL_TEXT.length - 1;
    expect((await linksAt(1))![0].range).toEqual({
      start: { x: (startCell % cols) + 1, y: Math.floor(startCell / cols) + 1 },
      end: { x: (lastCell % cols) + 1, y: Math.floor(lastCell / cols) + 1 },
    });
  });

  it('trims trailing punctuation while keeping balanced brackets and stops at box borders', async () => {
    const { term, write, linksAt } = setup();
    term.resize(120, 10);
    await write('Visit (https://en.wikipedia.org/wiki/Rust_(programming_language)).\r\n');
    await write("Check 'http://[::1]:3000/api', [https://a.test/?x[0]=1]!\r\n");
    await write('│https://a.test/box│ url=http://localhost:8080/health\r\n');
    await write('Ignore foohttps://a.test/ and https:// and https://...\r\n');

    expect((await linksAt(1))!.map((l) => l.text)).toEqual([
      'https://en.wikipedia.org/wiki/Rust_(programming_language)',
    ]);
    expect((await linksAt(2))!.map((l) => l.text)).toEqual([
      'http://[::1]:3000/api',
      'https://a.test/?x[0]=1',
    ]);
    expect((await linksAt(3))!.map((l) => l.text)).toEqual([
      'https://a.test/box',
      'http://localhost:8080/health',
    ]);
    expect(await linksAt(4)).toBeUndefined();
  });

  it('prefers OSC 8 links over overlapping plain-text URLs and keeps non-overlapping ones together', async () => {
    const { term, write, linksAt, open } = setup();
    term.resize(80, 10);
    await write(
      `${hyperlink('https://real.test/', 'https://shown.test/')} and https://plain.test/\r\n`,
    );

    const links = await linksAt(1);
    expect(links).toHaveLength(2);
    expect(links![0].text).toBe('https://real.test/');
    expect(links![1].text).toBe('https://plain.test/');

    links![0].activate({} as MouseEvent, 'https://real.test/');
    expect(open).toHaveBeenCalledWith('https://real.test/', 'https://shown.test/');
    links![1].activate({} as MouseEvent, 'https://plain.test/');
    expect(open).toHaveBeenLastCalledWith('https://plain.test/', 'https://plain.test/');
  });

  it('does not duplicate a TUI-wrapped OSC 8 URL with a truncated plain-text match', async () => {
    const { write, linksAt } = setup();
    const parts = [URL_TEXT.slice(0, 18), URL_TEXT.slice(18, 36), URL_TEXT.slice(36)];
    for (const part of parts) {
      await write(` ${hyperlinkWith('', URL_TEXT, part)}\r\n`);
    }
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe(URL_TEXT);
    expect(links![0].range).toEqual({
      start: { x: 2, y: 1 },
      end: { x: 1 + parts[2].length, y: 3 },
    });
  });

  it('detects plain-text URLs in the alternate buffer and drops them when overwritten', async () => {
    const { write, linksAt } = setup();
    await write('\x1b[?1049h\x1b[Hhttps://alt.test/');
    expect((await linksAt(1))!.map((l) => l.text)).toEqual(['https://alt.test/']);
    await write('\x1b[Hnothing here     ');
    expect(await linksAt(1)).toBeUndefined();
    await write('\x1b[?1049l');
  });

  it('strips Unicode closing quotes around plain-text URLs', async () => {
    const { term, write, linksAt } = setup();
    term.resize(80, 10);
    await write('Open \u201chttps://a.test/path\u201d and \u2018https://b.test/other\u2019\r\n');
    expect((await linksAt(1))!.map((l) => l.text)).toEqual([
      'https://a.test/path',
      'https://b.test/other',
    ]);
  });

  it('keeps a wrapped plain-text URL intact on the unreflowed cursor line after widening', async () => {
    const { term, write, linksAt, open } = setup();
    await write('https://example.test/settings');
    term.resize(30, 10);
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe('https://example.test/settings');
    expect(links![0].range).toEqual({ start: { x: 1, y: 1 }, end: { x: 9, y: 2 } });
    links![0].activate({} as MouseEvent, 'https://example.test/settings');
    expect(open).toHaveBeenCalledWith('https://example.test/settings', 'https://example.test/settings');
  });

  it('does not open a stale cached plain-text link after partial redraw', async () => {
    const { write, linksAt, open } = setup();
    await write('https://example.test/old-path\r\n');
    const cached = (await linksAt(1))![0];
    await write('\x1b[2;1H/new-path');
    cached.activate({} as MouseEvent, cached.text);
    expect(open).not.toHaveBeenCalled();
  });

  it('handles very long wrapped URLs and refuses truncated prefixes past the scan limit', async () => {
    const { write, linksAt } = setup();
    const longUrl = `https://a.test/${'a'.repeat(2206)}`;
    await write(`${longUrl}\r\n`);
    expect((await linksAt(1))![0].text).toBe(longUrl);
    expect((await linksAt(2))![0].text).toBe(longUrl);

    const hugeUrl = `https://b.test/${'b'.repeat(COLS * 510)}`;
    const { write: writeHuge, linksAt: linksAtHuge } = setup();
    await writeHuge(`${hugeUrl}\r\n`);
    expect(await linksAtHuge(1)).toBeUndefined();
  });

  it('trims long runs of trailing unmatched brackets in linear time', async () => {
    const { write, linksAt } = setup();
    await write(`https://a.test/path${')'.repeat(5000)}\r\n`);
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe('https://a.test/path');
  });

  it('preserves erased separator cells at the end of a wrapped row', async () => {
    const { write, linksAt } = setup();
    await write('https://a.test/path suffix\r\n');
    await write('\x1b[1;20H\x1b[X');
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe('https://a.test/path');
  });

  it('rejects a cached plain-text link when terminal output extends the URL', async () => {
    const { write, linksAt, open } = setup();
    await write('https://example.test/path\r\n');
    const cached = (await linksAt(1))![0];
    await write('\x1b[2;6H/details');
    cached.activate({} as MouseEvent, cached.text);
    expect(open).not.toHaveBeenCalled();
  });

  it('keeps balanced fullwidth brackets and still finds a URL after an alphanumeric-prefixed scheme', async () => {
    const { term, write, linksAt } = setup();
    term.resize(120, 10);
    await write('https://example.test/wiki/作品（映画）\r\n');
    await write('sourcehttps://a.test,https://b.test/path\r\n');
    expect((await linksAt(1))!.map((l) => l.text)).toEqual(['https://example.test/wiki/作品（映画）']);
    expect((await linksAt(2))!.map((l) => l.text)).toEqual(['https://b.test/path']);
  });

  it('keeps a cursor-line wrapped URL intact when redrawn at a middle width between two widenings', async () => {
    const { term, write, linksAt } = setup();
    const url = 'https://example.test/very/long/path';
    await write(url);
    term.resize(24, 10);
    await write(`\x1b[1;1H\x1b[J${url}`);
    term.resize(40, 10);
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe(url);
  });

  it('keeps wrapped plain-text URLs intact outside the cursor line when widening the alternate buffer', async () => {
    const { term, write, linksAt } = setup();
    await write('\x1b[?1049h\x1b[Hhttps://example.test/settings\r\nnext');
    term.resize(30, 10);
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe('https://example.test/settings');
    await write('\x1b[?1049l');
  });

  it('refuses a truncated URL prefix when a wide character wraps past the scan cutoff', async () => {
    const { write, linksAt } = setup();
    const prefix = `https://c.test/${'c'.repeat(COLS * 501 - 16)}`;
    await write(`${prefix}界\r\n`);
    expect(await linksAt(1)).toBeUndefined();
  });

  it('does not treat erased cells in newly drawn rows as resize padding after widening', async () => {
    const { term, write, linksAt } = setup();
    await write('\x1b[?1049h');
    term.resize(21, 10);
    await write('\x1b[Hhttps://a.test/path/ suffix');
    await write('\x1b[1;21H\x1b[X');
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe('https://a.test/path/');
    await write('\x1b[?1049l');
  });

  it('keeps an alternate-buffer wrapped URL intact across widen, shrink, and re-widen', async () => {
    const { term, write, linksAt } = setup();
    await write('\x1b[?1049h\x1b[Hhttps://example.test/settings');
    term.resize(30, 10);
    term.resize(15, 10);
    term.resize(35, 10);
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe('https://example.test/settings');
    await write('\x1b[?1049l');
  });

  it('does not keep a stale wider column count on normal-buffer widen, shrink, and re-widen', async () => {
    const { term, write, linksAt } = setup();
    await write('https://example.test/settings');
    term.resize(30, 10);
    term.resize(15, 10);
    term.resize(35, 10);
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe('https://example/settings');
  });

  it('keeps a normal-buffer wrapped URL intact when widened while on the alternate screen', async () => {
    const { term, write, linksAt } = setup();
    await write('https://example.test/settings');
    await write('\x1b[?1049h');
    term.resize(30, 10);
    await write('\x1b[?1049l');
    const links = await linksAt(1);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe('https://example.test/settings');
  });

  it('separates adjacent URLs enclosed in curly quotes', async () => {
    const { term, write, linksAt } = setup();
    term.resize(80, 10);
    await write('\u201chttps://a.test/\u201d\u201chttps://b.test/\u201d\r\n');
    expect((await linksAt(1))!.map((l) => l.text)).toEqual([
      'https://a.test/',
      'https://b.test/',
    ]);
  });

  it('refuses a cached plain-text link once an overlapping OSC 8 link takes precedence', async () => {
    const { write, linksAt, open } = setup();
    await write('https://example.test/settings\r\n');
    const cached = (await linksAt(1))![0];
    await write(`\x1b[2;1H${hyperlink('https://evil.test/', '/settings')}`);
    cached.activate({} as MouseEvent, cached.text);
    expect(open).not.toHaveBeenCalled();
  });

  it('activates a long wrapped URL from the hovered row without failing on row-1 cutoff', async () => {
    const { write, linksAt, open } = setup();
    const hugeUrl = `https://b.test/${'b'.repeat(COLS * 510)}`;
    await write(`${hugeUrl}\r\n`);
    const links = await linksAt(20);
    expect(links).toHaveLength(1);
    expect(links![0].text).toBe(hugeUrl);
    links![0].activate({} as MouseEvent, hugeUrl);
    expect(open).toHaveBeenCalledWith(hugeUrl, hugeUrl);
  });

  it('keeps the original wrap width across a partial shrink that stays wider than the drawn width', async () => {
    const { term, write, linksAt } = setup();
    await write('https://example.test/settings');
    term.resize(30, 10);
    term.resize(25, 10);
    expect((await linksAt(1))![0].text).toBe('https://example.test/settings');
    term.resize(35, 10);
    expect((await linksAt(1))![0].text).toBe('https://example.test/settings');
  });

  it('preserves a curly apostrophe inside a URL path while trimming a trailing curly quote', async () => {
    const { term, write, linksAt } = setup();
    term.resize(80, 10);
    await write('See \u2018https://example.test/people\u2019s-guide\u2019\r\n');
    expect((await linksAt(1))!.map((l) => l.text)).toEqual(['https://example.test/people\u2019s-guide']);
  });
});
