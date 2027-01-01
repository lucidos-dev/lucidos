import { groups, rows } from 'virtual:emoji-data';

export interface Emoji {
  emoji: string;
  name: string;
  shortcode: string;
  titles: string[];
  keywords: string[];
  order: number;
}

export type EmojiCounts = Record<string, number>;

export const FAVOURITES = ['👍', '❤️', '🎉', '💯', '🙏', '👀', '🔥', '✅'];

function normalize(term: string): string {
  return term.toLowerCase().trim().replace(/^:|:$/g, '').replace(/[_\s]+/g, ' ').replace(/(\S)-+/g, '$1 ').trim();
}

export const EMOJI: Emoji[] = rows.map(([emoji, name, shortcodes, keywords], order) => ({
  emoji,
  name,
  shortcode: `:${shortcodes[0] ?? name.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '_')}:`,
  titles: [name, ...shortcodes].map(normalize),
  keywords: keywords.map(normalize),
  order,
}));

export const EMOJI_SECTIONS = groups.map((title, group) => ({
  title,
  emoji: EMOJI.filter(({ order }) => rows[order][4] === group),
}));

const known = new Map(EMOJI.map(entry => [entry.emoji, entry]));

function entryFor(emoji: string): Emoji {
  return known.get(emoji)
    ?? { emoji, name: emoji, shortcode: '', titles: [], keywords: [], order: EMOJI.length };
}

const NO_MATCH = Infinity;

const MATCHERS: ((entry: Emoji, term: string) => boolean)[] = [
  ({ titles }, term) => titles.includes(term),
  ({ keywords }, term) => keywords.includes(term),
  ({ titles }, term) => titles.some(title => title.startsWith(term)),
  ({ titles }, term) => titles.some(title => title.includes(` ${term}`)),
  ({ keywords }, term) => keywords.some(keyword => keyword.startsWith(term)),
  ({ titles }, term) => term.length > 2 && titles.some(title => title.includes(term)),
];

function termRank(entry: Emoji, term: string): number {
  const rank = MATCHERS.findIndex(matches => matches(entry, term));
  return rank === -1 ? NO_MATCH : rank;
}

function queryRank(entry: Emoji, query: string, words: string[]): number {
  let weakest = 0;
  for (const word of words) {
    weakest = Math.max(weakest, termRank(entry, word));
    if (weakest === NO_MATCH) break;
  }
  return Math.min(termRank(entry, query), weakest);
}

function favouriteRank(emoji: string): number {
  const index = FAVOURITES.indexOf(emoji);
  return index === -1 ? FAVOURITES.length : index;
}

function byPreference(counts: EmojiCounts) {
  return (a: Emoji, b: Emoji) =>
    (counts[b.emoji] ?? 0) - (counts[a.emoji] ?? 0)
    || favouriteRank(a.emoji) - favouriteRank(b.emoji)
    || a.order - b.order;
}

function isOneEmoji(text: string): boolean {
  if (!/^\p{Extended_Pictographic}/u.test(text) || typeof Intl.Segmenter !== 'function') return false;
  const [, second] = new Intl.Segmenter().segment(text);
  return second === undefined;
}

export function searchEmoji(input: string, counts: EmojiCounts): Emoji[] {
  const pasted = input.trim();
  if (known.has(pasted) || isOneEmoji(pasted)) return [entryFor(pasted)];
  const query = normalize(input);
  if (!query) return [];
  const words = [...new Set(query.split(' '))];
  const prefer = byPreference(counts);
  return EMOJI
    .map(entry => ({ entry, rank: queryRank(entry, query, words) }))
    .filter(({ rank }) => rank !== NO_MATCH)
    .sort((a, b) => a.rank - b.rank || prefer(a.entry, b.entry))
    .map(({ entry }) => entry);
}

export function frequentEmoji(counts: EmojiCounts): Emoji[] {
  return [...new Set([...Object.keys(counts), ...FAVOURITES])]
    .map(entryFor)
    .sort(byPreference(counts))
    .slice(0, FAVOURITES.length);
}
