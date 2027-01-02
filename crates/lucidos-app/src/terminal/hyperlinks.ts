import type {
  IBuffer, IBufferCell, IBufferCellPosition, IBufferLine, IBufferRange, IDisposable, ILink, IMarker, Terminal,
} from '@xterm/xterm';

export const MAX_TRACKED_HYPERLINKS = 500;

const OPENABLE_PROTOCOLS = new Set(['http:', 'https:']);
const PLAIN_URL_RE = /https?:\/\/[^\s<>"`{}\\|^\x00-\x1f\x7f\u2018\u201c\u201d\u2500-\u259f]+/gi;
const TRAILING_PUNCTUATION = new Set([
  '.', ',', ';', ':', '!', '?', "'", '"',
  '\u2019', '\u201d', '\u00bb', '\u203a', '\u300d', '\u300f',
  '\u3002', '\uff0c', '\uff1b', '\uff1a', '\uff01', '\uff1f',
]);
const BRACKET_PAIRS: ReadonlyArray<readonly [string, string]> = [
  ['(', ')'],
  ['[', ']'],
  ['\uff08', '\uff09'],
  ['\uff3b', '\uff3d'],
];
const MAX_WRAPPED_SCAN_ROWS = 500;

interface Anchor {
  head: IMarker;
  offset: number;
  drawnRow: number;
  drawnCol: number;
}

type BufferType = IBuffer['type'];

interface Placement {
  range: IBufferRange;
  cols: number;
}

interface Hyperlink {
  uri: string;
  id: string;
  buffer: BufferType;
  start: Anchor;
  end: Anchor;
  drawnCols: number;
  text: string;
}

interface VisibleLink {
  link: Hyperlink;
  range: IBufferRange;
}

interface LinkGroup {
  uri: string;
  id: string;
  range: IBufferRange;
  parts: string[];
  joinedTrimmed: string;
}

export type OpenHyperlink = (uri: string, label: string) => void;

export function hyperlinkId(oscData: string): string {
  const separator = oscData.indexOf(';');
  if (separator <= 0) return '';
  for (const param of oscData.slice(0, separator).split(':')) {
    if (param.startsWith('id=')) return param.slice(3);
  }
  return '';
}

export function hyperlinkTarget(oscData: string): string {
  const separator = oscData.indexOf(';');
  return separator === -1 ? '' : oscData.slice(separator + 1);
}

export function labelShowsTarget(label: string, uri: string): boolean {
  return label.trim() === uri;
}

function openable(uri: string): boolean {
  try {
    return OPENABLE_PROTOCOLS.has(new URL(uri).protocol);
  } catch {
    return false;
  }
}

function before(a: IBufferCellPosition, b: IBufferCellPosition): boolean {
  return a.y < b.y || (a.y === b.y && a.x < b.x);
}

function overlaps(a: IBufferRange, b: IBufferRange): boolean {
  return !before(a.end, b.start) && !before(b.end, a.start);
}

function alive(link: Hyperlink): boolean {
  return !link.start.head.isDisposed && !link.end.head.isDisposed;
}

function gapIsBlank(buffer: IBuffer, end: IBufferCellPosition, start: IBufferCellPosition): boolean {
  const tail = buffer.getLine(end.y - 1)?.translateToString(false, end.x) ?? '';
  if (tail.trim() !== '') return false;
  const lead = buffer.getLine(start.y - 1)?.translateToString(false, 0, start.x - 1) ?? '';
  return lead.trim() === '';
}

function groupVisibleLinks(visible: VisibleLink[], buffer: IBuffer): LinkGroup[] {
  visible.sort((a, b) => a.range.start.y - b.range.start.y || a.range.start.x - b.range.start.x);
  const groups: LinkGroup[] = [];
  for (const { link, range } of visible) {
    const trimmed = link.text.trim();
    const prev = groups[groups.length - 1];
    const consecutive =
      prev &&
      prev.uri === link.uri &&
      range.start.y === prev.range.end.y + 1 &&
      gapIsBlank(buffer, prev.range.end, range.start);
    const sameId = consecutive && prev.id !== '' && link.id === prev.id;
    const wrappedUrl =
      consecutive &&
      prev.id === '' &&
      link.id === '' &&
      prev.joinedTrimmed.length > 0 &&
      trimmed.length > 0 &&
      prev.uri.startsWith(prev.joinedTrimmed + trimmed);
    if (sameId || wrappedUrl) {
      prev.range = { start: prev.range.start, end: range.end };
      prev.parts.push(link.text);
      prev.joinedTrimmed += trimmed;
    } else {
      groups.push({
        uri: link.uri,
        id: link.id,
        range,
        parts: [link.text],
        joinedTrimmed: trimmed,
      });
    }
  }
  return groups;
}

function groupLabel(group: LinkGroup): string {
  if (group.parts.length === 1) return group.parts[0];
  if (group.uri.startsWith(group.joinedTrimmed)) return group.joinedTrimmed;
  return group.parts.map((part) => part.trim()).filter(Boolean).join(' ');
}

interface PlainUrlMatch {
  uri: string;
  range: IBufferRange;
}

interface UnreflowedLine {
  head: IMarker | null;
  row: number;
  cols: number;
}

function sameRange(a: IBufferRange, b: IBufferRange): boolean {
  return (
    a.start.x === b.start.x &&
    a.start.y === b.start.y &&
    a.end.x === b.end.x &&
    a.end.y === b.end.y
  );
}

function trimTrailingUrlPunctuation(raw: string): string {
  const balance = BRACKET_PAIRS.map(() => 0);
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    for (let p = 0; p < BRACKET_PAIRS.length; p++) {
      if (ch === BRACKET_PAIRS[p][0]) balance[p]++;
      else if (ch === BRACKET_PAIRS[p][1]) balance[p]--;
    }
  }
  let end = raw.length;
  while (end > 0) {
    const last = raw[end - 1];
    if (TRAILING_PUNCTUATION.has(last)) {
      end--;
      continue;
    }
    let trimmedBracket = false;
    for (let p = 0; p < BRACKET_PAIRS.length; p++) {
      if (last === BRACKET_PAIRS[p][1] && balance[p] < 0) {
        balance[p]++;
        end--;
        trimmedBracket = true;
        break;
      }
    }
    if (trimmedBracket) continue;
    break;
  }
  return raw.slice(0, end);
}

function tailIsEmpty(line: IBufferLine, from: number, cell: IBufferCell): boolean {
  for (let col = from; col < line.length; col++) {
    if (!line.getCell(col, cell)) return false;
    if (cell.getChars() !== '' || cell.getWidth() !== 1) return false;
  }
  return true;
}

function scanPlainUrls(
  buffer: IBuffer,
  y: number,
  wrappedCols: (row: number, head: number, line: IBufferLine, cell: IBufferCell) => number,
): PlainUrlMatch[] {
  const row = y - 1;
  if (row < 0 || row >= buffer.length) return [];

  let head = row;
  while (head > 0 && row - head < MAX_WRAPPED_SCAN_ROWS && buffer.getLine(head)?.isWrapped) {
    head--;
  }
  let tail = row;
  while (tail + 1 < buffer.length && tail - row < MAX_WRAPPED_SCAN_ROWS && buffer.getLine(tail + 1)?.isWrapped) {
    tail++;
  }
  const truncatedStart = head > 0 && (buffer.getLine(head)?.isWrapped ?? false);
  const truncatedEnd = tail + 1 < buffer.length && (buffer.getLine(tail + 1)?.isWrapped ?? false);

  const cell = buffer.getNullCell();
  const chunks: string[] = [];
  const cellStarts: IBufferCellPosition[] = [];
  const cellEnds: IBufferCellPosition[] = [];
  for (let r = head; r <= tail; r++) {
    const line = buffer.getLine(r);
    if (!line) break;
    const limit = r < tail || truncatedEnd ? wrappedCols(r, head, line, cell) : line.length;
    for (let col = 0; col < limit; col++) {
      if (!line.getCell(col, cell)) continue;
      const width = cell.getWidth();
      if (width === 0) continue;
      const chars = cell.getChars() || ' ';
      const start: IBufferCellPosition = { x: col + 1, y: r + 1 };
      const end: IBufferCellPosition = { x: col + width, y: r + 1 };
      chunks.push(chars);
      for (let i = 0; i < chars.length; i++) {
        cellStarts.push(start);
        cellEnds.push(end);
      }
    }
  }

  const text = chunks.join('');
  if (!text) return [];

  const matches: PlainUrlMatch[] = [];
  PLAIN_URL_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = PLAIN_URL_RE.exec(text)) !== null) {
    if (match.index > 0 && /[A-Za-z0-9]/.test(text[match.index - 1])) {
      PLAIN_URL_RE.lastIndex = match.index + 1;
      continue;
    }
    const matchEnd = match.index + match[0].length;
    if ((truncatedStart && match.index === 0) || (truncatedEnd && matchEnd === text.length)) continue;
    const uri = trimTrailingUrlPunctuation(match[0]);
    if (!uri || !openable(uri)) continue;
    const range: IBufferRange = {
      start: cellStarts[match.index],
      end: cellEnds[match.index + uri.length - 1],
    };
    if (y < range.start.y || y > range.end.y) continue;
    matches.push({ uri, range });
  }
  return matches;
}

export function installHyperlinks(term: Terminal, open: OpenHyperlink): IDisposable {
  let links: Hyperlink[] = [];
  let pending: { uri: string; id: string; buffer: BufferType; start: Anchor } | null = null;
  let lastCols = term.cols;
  let unreflowed: UnreflowedLine | null = null;
  const altRowCols = new Map<number, number>();
  const activeBuffer = (): BufferType => term.buffer.active.type;

  const wrapsIntoNext = (y: number): boolean => term.buffer.active.getLine(y + 1)?.isWrapped ?? false;

  const cellsInRow = (y: number, cols = term.cols): number => {
    const buffer = term.buffer.active;
    if (!wrapsIntoNext(y)) return cols;
    const last = buffer.getLine(y)?.getCell(cols - 1);
    const next = buffer.getLine(y + 1)?.getCell(0);
    const padded = last?.getChars() === '' && last.getWidth() === 1 && next?.getWidth() === 2;
    return padded ? cols - 1 : cols;
  };

  const unreflowedRow = (): number | null => {
    if (!unreflowed) return null;
    if (unreflowed.head) return unreflowed.head.isDisposed ? null : unreflowed.head.line;
    return unreflowed.row;
  };

  const clearUnreflowed = () => {
    unreflowed?.head?.dispose();
    unreflowed = null;
  };

  const wrappedCols = (r: number, head: number, line: IBufferLine, cell: IBufferCell): number => {
    const bufferType = activeBuffer();
    if (bufferType === 'alternate') {
      const w = altRowCols.get(r);
      if (w !== undefined && w < line.length && tailIsEmpty(line, w, cell)) return cellsInRow(r, w);
    } else if (
      unreflowed &&
      unreflowedRow() === head &&
      unreflowed.cols < line.length &&
      tailIsEmpty(line, unreflowed.cols, cell)
    ) {
      return cellsInRow(r, unreflowed.cols);
    }
    return cellsInRow(r, line.length);
  };

  const trackNormalUnreflowed = (prevCols: number) => {
    const normal = term.buffer.normal;
    const cursorRow = normal.baseY + normal.cursorY;
    let head = cursorRow;
    while (head > 0 && normal.getLine(head)?.isWrapped) head--;
    if (!(normal.getLine(head + 1)?.isWrapped ?? false)) return;
    const cell = normal.getNullCell();
    const headLine = normal.getLine(head);
    const keep =
      unreflowed &&
      unreflowedRow() === head &&
      headLine &&
      unreflowed.cols < headLine.length &&
      tailIsEmpty(headLine, unreflowed.cols, cell);
    if (!keep) {
      clearUnreflowed();
      const headMarker = term.buffer.active.type === 'normal' ? term.registerMarker(head - cursorRow) : null;
      unreflowed = { head: headMarker, row: head, cols: prevCols };
    }
  };

  const resize = term.onResize(({ cols }) => {
    if (cols > lastCols) {
      const buffer = term.buffer.active;
      const cell = buffer.getNullCell();
      if (buffer.type === 'alternate') {
        for (let r = 0; r < buffer.length; r++) {
          if (!wrapsIntoNext(r)) {
            altRowCols.delete(r);
            continue;
          }
          const line = buffer.getLine(r);
          if (!line) continue;
          const prev = altRowCols.get(r);
          if (prev !== undefined && prev < line.length && tailIsEmpty(line, prev, cell)) continue;
          if (lastCols < line.length && tailIsEmpty(line, lastCols, cell)) {
            altRowCols.set(r, lastCols);
          } else {
            altRowCols.delete(r);
          }
        }
      }
      trackNormalUnreflowed(lastCols);
    } else if (cols < lastCols && unreflowed && cols <= unreflowed.cols) {
      clearUnreflowed();
    }
    lastCols = cols;
  });

  const bufferChange = term.buffer.onBufferChange(() => {
    altRowCols.clear();
    if (term.buffer.active.type === 'normal' && unreflowed && !unreflowed.head) {
      const normal = term.buffer.normal;
      const cursorRow = normal.baseY + normal.cursorY;
      let head = cursorRow;
      while (head > 0 && normal.getLine(head)?.isWrapped) head--;
      unreflowed.row = head;
      unreflowed.head = term.registerMarker(head - cursorRow);
    }
  });

  const writeParsed = term.onWriteParsed(() => {
    const buffer = term.buffer.active;
    const cell = buffer.getNullCell();
    if (buffer.type === 'alternate') {
      for (const [r, w] of altRowCols) {
        const line = buffer.getLine(r);
        if (!line || !wrapsIntoNext(r) || !tailIsEmpty(line, w, cell)) altRowCols.delete(r);
      }
    } else if (unreflowed) {
      const head = unreflowedRow();
      const headLine = head === null ? undefined : buffer.getLine(head);
      if (head === null || !headLine || !wrapsIntoNext(head) || !tailIsEmpty(headLine, unreflowed.cols, cell)) {
        clearUnreflowed();
      }
    }
  });

  const cellAt = (anchor: Anchor, offset: number): IBufferCellPosition => {
    let y = anchor.head.line;
    if (offset < 0) return { x: term.cols + offset + 1, y };
    while (offset >= cellsInRow(y) && wrapsIntoNext(y)) {
      offset -= cellsInRow(y);
      y++;
    }
    return { x: offset + 1, y: y + 1 };
  };

  const drawnCellAt = (anchor: Anchor, shift: number, cols: number): IBufferCellPosition => {
    const col = anchor.drawnCol + shift;
    const wrap = col >= cols ? 1 : col < 0 ? -1 : 0;
    return { x: col - wrap * cols + 1, y: anchor.head.line + anchor.drawnRow + wrap + 1 };
  };

  const placements = (link: Hyperlink): Placement[] => [
    {
      range: { start: cellAt(link.start, link.start.offset), end: cellAt(link.end, link.end.offset - 1) },
      cols: term.cols,
    },
    {
      range: { start: drawnCellAt(link.start, 0, link.drawnCols), end: drawnCellAt(link.end, -1, link.drawnCols) },
      cols: link.drawnCols,
    },
  ];

  const textIn = ({ range, cols }: Placement): string => {
    const buffer = term.buffer.active;
    let text = '';
    for (let y = range.start.y; y <= range.end.y; y++) {
      const line = buffer.getLine(y - 1);
      if (!line) return '';
      const from = y === range.start.y ? range.start.x - 1 : 0;
      const to = y === range.end.y ? range.end.x : cellsInRow(y - 1, cols);
      text += line.translateToString(false, from, to);
    }
    return text;
  };

  const shownRange = (link: Hyperlink): IBufferRange | undefined =>
    placements(link).find((placement) => textIn(placement) === link.text)?.range;

  const anchorAtCursor = (): Anchor => {
    const buffer = term.buffer.active;
    const row = buffer.baseY + buffer.cursorY;
    let head = row;
    while (head > 0 && buffer.getLine(head)?.isWrapped) head--;
    let offset = buffer.cursorX;
    for (let y = head; y < row; y++) offset += cellsInRow(y);
    return { head: term.registerMarker(head - row), offset, drawnRow: row - head, drawnCol: buffer.cursorX };
  };

  const disposeLink = (link: Hyperlink) => {
    link.start.head.dispose();
    link.end.head.dispose();
  };

  const dropPending = () => {
    pending?.start.head.dispose();
    pending = null;
  };

  const close = () => {
    if (!pending) return;
    const { uri, id, buffer, start } = pending;
    pending = null;
    const link: Hyperlink = { uri, id, buffer, start, end: anchorAtCursor(), drawnCols: term.cols, text: '' };
    const placement = alive(link) && buffer === activeBuffer() ? placements(link)[0] : null;
    link.text = placement && !before(placement.range.end, placement.range.start) ? textIn(placement) : '';
    if (!placement || !link.text) {
      disposeLink(link);
      return;
    }
    const { range } = placement;
    links = links.filter((old) => {
      const replaced =
        alive(old) && old.buffer === buffer && placements(old).some((drawn) => overlaps(drawn.range, range));
      if (replaced) disposeLink(old);
      return !replaced;
    });
    links.push(link);
    while (links.length > MAX_TRACKED_HYPERLINKS) disposeLink(links.shift()!);
  };

  const osc = term.parser.registerOscHandler(8, (data) => {
    close();
    dropPending();
    const uri = hyperlinkTarget(data);
    if (uri && openable(uri)) pending = { uri, id: hyperlinkId(data), buffer: activeBuffer(), start: anchorAtCursor() };
    return true;
  });

  const visibleOscGroups = (): LinkGroup[] => {
    links = links.filter((link) => {
      if (alive(link)) return true;
      disposeLink(link);
      return false;
    });
    const buffer = activeBuffer();
    const visible: VisibleLink[] = [];
    for (const link of links) {
      if (link.buffer !== buffer) continue;
      const range = shownRange(link);
      if (range) visible.push({ link, range });
    }
    return groupVisibleLinks(visible, term.buffer.active);
  };

  const provider = term.registerLinkProvider({
    provideLinks(y, callback) {
      const buffer = activeBuffer();
      const groups = visibleOscGroups();
      const found: ILink[] = [];
      for (const group of groups) {
        if (y < group.range.start.y || y > group.range.end.y) continue;
        const label = groupLabel(group);
        found.push({ range: group.range, text: group.uri, activate: () => open(group.uri, label) });
      }
      for (const match of scanPlainUrls(term.buffer.active, y, wrappedCols)) {
        if (groups.some((group) => overlaps(group.range, match.range))) continue;
        const { uri, range } = match;
        found.push({
          range,
          text: uri,
          activate: () => {
            const active = term.buffer.active;
            if (
              active.type === buffer &&
              !visibleOscGroups().some((group) => overlaps(group.range, range)) &&
              scanPlainUrls(active, y, wrappedCols).some(
                (current) => current.uri === uri && sameRange(current.range, range),
              )
            ) {
              open(uri, uri);
            }
          },
        });
      }
      callback(found.length ? found : undefined);
    },
  });

  return {
    dispose() {
      osc.dispose();
      resize.dispose();
      bufferChange.dispose();
      writeParsed.dispose();
      provider.dispose();
      dropPending();
      clearUnreflowed();
      altRowCols.clear();
      links.forEach(disposeLink);
      links = [];
    },
  };
}
