import { describe, expect, it, vi } from 'vitest';
import unicode from 'unicode-emoji-json/data-by-emoji.json';
import { EMOJI, EMOJI_SECTIONS, FAVOURITES, frequentEmoji, searchEmoji } from './emojiSearch';

const first = (query: string, counts = {}) => searchEmoji(query, counts)[0]?.emoji;

describe('emoji search', () => {
  it.each([
    ['tada', '🎉'], [':tada:', '🎉'], ['party popper', '🎉'], ['TADA ', '🎉'],
    ['hundred', '💯'], ['100', '💯'], [':100:', '💯'],
    ['+1', '👍'], ['thumbs up', '👍'], ['thumbsup', '👍'], ['love', '❤️'], ['heart', '❤️'],
    ['fire', '🔥'], ['eyes', '👀'], ['pray', '🙏'], ['clap', '👏'], ['rocket', '🚀'],
    ['white_check_mark', '✅'], ['norway', '🇳🇴'], ['joy', '😂'],
    ['-1', '👎'], [':-1:', '👎'],
  ])('puts the emoji people mean by "%s" first', (query, emoji) => {
    expect(first(query)).toBe(emoji);
  });

  it('never lifts a weaker match over a stronger one because it is used often', () => {
    expect(searchEmoji('party', {}).map(e => e.emoji)).toContain('🍕');
    expect(first('tada', { '🍕': 500 })).toBe('🎉');
    expect(first('fire', { '🧯': 500 })).toBe('🔥');
  });

  it('breaks a tie by what the reader uses', () => {
    expect(first('love', { '😍': 3 })).toBe('😍');
  });

  it('matches every word of a query', () => {
    expect(first('heart red')).toBe('❤️');
    expect(searchEmoji('party qqqq', {})).toEqual([]);
  });

  it('survives a huge pasted text', () => {
    expect(searchEmoji('ab '.repeat(300_000), {})).toEqual(searchEmoji('ab', {}));
    expect(searchEmoji('qqqq '.repeat(300_000), {})).toEqual([]);
  });

  it('keeps the minus of ":-1:" apart from the number one', () => {
    const one = searchEmoji('1', {}).map(e => e.emoji);
    expect(one).toContain('1️⃣');
    expect(one[0]).not.toBe('👎');
  });

  it('reads no further than the second symbol to rule out a single emoji', () => {
    let read = 0;
    const segment = vi.spyOn(Intl.Segmenter.prototype, 'segment').mockImplementation(function* () {
      while (read < 10) { read++; yield { segment: '🎉' }; }
    } as never);
    try {
      expect(searchEmoji('🎉🎉🎉🎉', {})).toEqual([]);
    } finally { segment.mockRestore(); }
    expect(read).toBe(2);
  });

  it('finds nothing for a word no emoji carries, or for an empty query', () => {
    expect(searchEmoji('qqqqqqqq', {})).toEqual([]);
    expect(searchEmoji('  ', {})).toEqual([]);
  });

  it('accepts one pasted emoji, known or not, and no more than one', () => {
    expect(first('🎉')).toBe('🎉');
    expect(first('👍🏽')).toBe('👍🏽');
    expect(first('👍👍')).toBeUndefined();
  });
});

describe('the emoji the picker offers', () => {
  it('carries every emoji of the source, titled by its name', () => {
    const source = Object.entries(unicode);
    expect(EMOJI.map(e => e.emoji)).toEqual(source.map(([emoji]) => emoji));
    expect(EMOJI_SECTIONS.flatMap(s => s.emoji)).toHaveLength(source.length);
    expect(EMOJI.map(e => e.name)).toEqual(source.map(([, { name }]) => name));
    expect(EMOJI.filter(e => !e.titles[0]).map(e => e.name)).toEqual([]);
  });

  it('finds by name each emoji that carries no shortcode, and a spread of the rest', () => {
    const sample = EMOJI.filter((e, i) => e.titles.length === 1 || i % 40 === 0);
    expect(sample.length).toBeGreaterThan(44);
    const lost = sample.filter(e => !searchEmoji(e.name, {}).includes(e));
    expect(lost.map(e => e.name)).toEqual([]);
  });

  it('leads with the most used, then fills up with the favourites', () => {
    expect(frequentEmoji({}).map(e => e.emoji)).toEqual(FAVOURITES);
    const mine = frequentEmoji({ '🚀': 5, '👍🏽': 9 }).map(e => e.emoji);
    expect(mine.slice(0, 3)).toEqual(['👍🏽', '🚀', FAVOURITES[0]]);
    expect(mine).toHaveLength(FAVOURITES.length);
  });
});
