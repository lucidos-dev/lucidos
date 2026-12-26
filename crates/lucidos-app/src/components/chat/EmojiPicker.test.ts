import { expect, it } from 'vitest';
import { emojiChoices } from './EmojiPicker';

it('ranks frequent emoji first and searches names or a pasted grapheme', () => {
  const counts = { '👍': 3, '❤️': 5 };
  expect(emojiChoices('', counts).slice(0, 2)).toEqual(['❤️', '👍']);
  expect(emojiChoices(' THUMBS UP ', counts)).toContain('👍');
  expect(emojiChoices('norway', counts)).toContain('🇳🇴');
  expect(emojiChoices('👍🏽', counts)).toContain('👍🏽');
  expect(emojiChoices('not an emoji', counts)).toEqual([]);
  expect(emojiChoices('👍👍', counts)).toEqual([]);
});
