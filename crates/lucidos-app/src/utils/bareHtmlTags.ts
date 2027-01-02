import type { marked as Marked, Token, Tokens, TokensList } from 'marked';
import { makeInertBody } from './escapeHtml';
import { escapeHtmlAttr } from './escapeHtmlAttr';

type Place = 'paragraph' | 'flow';

interface Tag {
  name: string;
  start: number;
  end: number;
  complete: boolean;
  allowed: boolean;
  within?: Tag;
  opener?: Tag;
  selfClosed?: boolean;
}

interface Scope {
  place: Place;
  start: number;
  inlineReach: number;
  blockReach: number;
  itemHead?: Token;
}

type HtmlToken = Tokens.HTML | Tokens.Tag;

interface HtmlSite {
  token: HtmlToken;
  siblings: Token[];
  tags: Tag[];
}

interface ElementTraits {
  known: boolean;
  isVoid: boolean;
  fitsParagraph: boolean;
}

const TAG_OR_COMMENT = /<!--[\s\S]*?(?:-->|$)|<(\/?)([a-zA-Z][\w:-]*)((?:"[^"]*"|'[^']*'|[^'"<>])*)>/g;
const MARKDOWN_READS_AS_TAG = /^<\/?[a-z][\w-]*[\s/>]/i;
const PLAIN_ELEMENT_NAME = /^[a-z][a-z0-9]*$/;
const NAME_RUNS_ON = /^(?!\/$)\S/;
const UNQUOTED_VALUE_AT_END = /=\s*[^\s"']+$/;
const TAG_PLACEHOLDER = '\uFDD0';
const COPY_BLOCK_TAG = 'copy';
const MEANS_SOMETHING_BARE = new Set(['br', 'hr', 'wbr']);
const FOREIGN_ROOTS = new Set(['svg', 'math']);
const DOCUMENT_METADATA = new Set(['title', 'style']);
const END_TAG_IS_OPTIONAL = new Set([
  'li', 'p', 'dt', 'dd', 'tr', 'td', 'th', 'thead', 'tbody', 'tfoot', 'colgroup', 'rt', 'rp', 'option', 'optgroup',
]);

import { pageOwned } from '../store/workspaceState';

const traitsByName = pageOwned(new Map<string, ElementTraits>());

function elementTraits(name: string): ElementTraits {
  const cached = traitsByName.get(name);
  if (cached) return cached;
  if (!PLAIN_ELEMENT_NAME.test(name)) return { known: false, isVoid: false, fitsParagraph: false };
  const body = makeInertBody();
  if (!body) return { known: true, isVoid: false, fitsParagraph: true };
  const element = body.ownerDocument.createElement(name);
  body.innerHTML = `<p><${name}>`;
  const traits = {
    known: FOREIGN_ROOTS.has(name) || !(element instanceof HTMLUnknownElement),
    isVoid: !element.outerHTML.includes('</'),
    fitsParagraph: !DOCUMENT_METADATA.has(name) && body.querySelector(name)?.parentElement?.tagName === 'P',
  };
  traitsByName.set(name, traits);
  return traits;
}

const isHtml = (token: Token): token is HtmlToken => token.type === 'html';

const isLive = (tag: Tag): boolean =>
  tag.opener ? isLive(tag.opener) : tag.complete && tag.allowed && (!tag.within || isLive(tag.within));

function closeOpener(tag: Tag, open: Tag[], reach: number): void {
  const at = open.map((candidate) => candidate.name).lastIndexOf(tag.name);
  if (at < reach) return;
  tag.opener = open[at];
  open[at].complete = true;
  endWithParent(open, at + 1);
  open.length = at;
}

function endWithParent(open: Tag[], from: number): void {
  for (let i = open.length - 1; i >= from; i -= 1) {
    if (!END_TAG_IS_OPTIONAL.has(open[i].name)) continue;
    open[i].complete = true;
    open[i].within = open[i - 1];
  }
}

function endSiblingBefore(tag: Tag, open: Tag[], start: number): void {
  if (!END_TAG_IS_OPTIONAL.has(tag.name)) return;
  for (let i = open.length - 1; i >= start && END_TAG_IS_OPTIONAL.has(open[i].name); i -= 1) {
    if (open[i].name !== tag.name) continue;
    endWithParent(open, i);
    open.length = i;
    return;
  }
}

function readTags(raw: string, place: Place, open: Tag[], start: number, reachAt: (at: number) => number): Tag[] {
  const tags: Tag[] = [];
  for (const match of raw.matchAll(TAG_OR_COMMENT)) {
    const [text, slash, written, attributes] = match;
    const name = written?.toLowerCase();
    if (!name) continue;
    const nameRunsOn = NAME_RUNS_ON.test(attributes);
    if (name === COPY_BLOCK_TAG && !nameRunsOn) continue;
    const tag: Tag = { name, start: match.index, end: match.index + text.length, complete: false, allowed: false };
    tags.push(tag);
    if (nameRunsOn) continue;
    if (slash) {
      closeOpener(tag, open, reachAt(tag.start));
      continue;
    }
    const foreignRoot = open.find((candidate) => FOREIGN_ROOTS.has(candidate.name));
    const selfClosed = attributes.endsWith('/') && !UNQUOTED_VALUE_AT_END.test(attributes);
    if (foreignRoot) {
      tag.allowed = true;
      tag.within = foreignRoot;
      tag.complete = selfClosed;
    } else {
      const { known, isVoid, fitsParagraph } = elementTraits(name);
      const hasAttributes = attributes.replace(/\/$/, '').trim() !== '';
      tag.allowed = known && (place === 'flow' || fitsParagraph);
      tag.complete = (isVoid || selfClosed) && (hasAttributes || MEANS_SOMETHING_BARE.has(name));
      tag.selfClosed = selfClosed && !isVoid;
      if (isVoid) continue;
      if (tag.allowed) endSiblingBefore(tag, open, start);
    }
    if (!selfClosed) open.push(tag);
  }
  return tags;
}

function collectSites(tokens: Token[], scope: Scope, open: Tag[], sites: HtmlSite[]): void {
  const collectInside = (inner: Token[], changes: Partial<Scope>) => {
    const start = open.length;
    collectSites(inner, { ...scope, start, ...changes }, open, sites);
    open.length = Math.min(open.length, start);
  };
  for (const token of tokens) {
    const sealed = { inlineReach: open.length, blockReach: open.length };
    if (isHtml(token)) {
      const place = token.block ? 'flow' : scope.place;
      const reachAt = (at: number) => {
        const besideBullet = token === scope.itemHead && !token.raw.slice(0, at).includes('\n');
        return token.block && !besideBullet ? scope.blockReach : scope.inlineReach;
      };
      sites.push({ token, siblings: tokens, tags: readTags(token.raw, place, open, scope.start, reachAt) });
    } else if (token.type === 'list') {
      const { items } = token as Tokens.List;
      for (const item of items) {
        const endsList = item === items[items.length - 1];
        collectInside(item.tokens, {
          place: 'paragraph', ...sealed, itemHead: item.tokens[0], ...(endsList && { blockReach: scope.blockReach }),
        });
      }
    } else if (token.type === 'table') {
      const { header, rows } = token as Tokens.Table;
      for (const cell of [header, ...rows].flat()) collectInside(cell.tokens, { place: 'flow', ...sealed });
    } else if (token.type === 'blockquote') {
      collectInside((token as Tokens.Blockquote).tokens, { place: 'paragraph', ...sealed });
    } else if (token.type !== 'image' && 'tokens' in token && token.tokens) {
      collectInside(token.tokens, {});
    }
  }
}

const startsItsLine = (raw: string, tag: Tag): boolean =>
  raw.slice(raw.lastIndexOf('\n', tag.start - 1) + 1, tag.start).trim() === '';

function rewrite(raw: string, tags: Tag[], replace: (text: string, tag: Tag) => string): string {
  let out = '';
  let from = 0;
  for (const tag of tags) {
    out += raw.slice(from, tag.start) + replace(raw.slice(tag.start, tag.end), tag);
    from = tag.end;
  }
  return out + raw.slice(from);
}

function withPlaceholdersRestored<T>(value: T): T {
  if (typeof value === 'string') return value.split(TAG_PLACEHOLDER).join('<') as T;
  if (value !== null && typeof value === 'object') {
    for (const [key, part] of Object.entries(value)) (value as Record<string, unknown>)[key] = withPlaceholdersRestored(part);
  }
  return value;
}

function asMarkdown({ token, tags }: HtmlSite): string | null {
  const [first] = tags;
  if (!token.block || !first || isLive(first) || token.raw.slice(0, first.start).trim() !== '') return null;
  return rewrite(token.raw, tags, (text, tag) => {
    const startsHtml = tag === first
      || (!isLive(tag) && startsItsLine(token.raw, tag) && MARKDOWN_READS_AS_TAG.test(text));
    return startsHtml ? TAG_PLACEHOLDER + text.slice(1) : text;
  });
}

function settleTags({ token, tags }: HtmlSite): void {
  if (tags.length === 0) return;
  if (!token.block && !isLive(tags[0])) {
    Object.assign(token, { type: 'text', text: token.raw, escaped: false });
    return;
  }
  token.text = rewrite(token.raw, tags, (text, tag) => {
    if (!isLive(tag)) return escapeHtmlAttr(text);
    return tag.selfClosed ? `${text.replace(/\/>$/, '>')}</${tag.name}>` : text;
  });
}

function unescapeRawText(tokens: Token[], marked: typeof Marked): void {
  marked.walkTokens(tokens, (token) => {
    if (token.type === 'text' && 'escaped' in token) token.escaped = false;
  });
}

export function keepBareTagsAsText<T extends Token[] | TokensList>(tokens: T, marked: typeof Marked): T {
  let sites: HtmlSite[];
  for (;;) {
    sites = [];
    collectSites(tokens, { place: 'paragraph', start: 0, inlineReach: 0, blockReach: 0 }, [], sites);
    const reread = new Map<Token[], Map<Token, string>>();
    for (const site of sites) {
      const markdown = asMarkdown(site);
      if (markdown === null) continue;
      if (!reread.has(site.siblings)) reread.set(site.siblings, new Map());
      reread.get(site.siblings)?.set(site.token, markdown);
    }
    if (reread.size === 0) break;
    const links = 'links' in tokens ? tokens.links : {};
    for (const [siblings, markdownByToken] of reread) {
      const next = siblings.flatMap((token) => {
        const markdown = markdownByToken.get(token);
        if (markdown === undefined) return [token];
        const lexer = new marked.Lexer(marked.defaults);
        lexer.tokens.links = links;
        return withPlaceholdersRestored([...lexer.lex(markdown)]);
      });
      siblings.length = 0;
      for (const token of next) siblings.push(token);
    }
  }
  if (sites.length > 0) {
    sites.forEach(settleTags);
    unescapeRawText(tokens, marked);
  }
  return tokens;
}
