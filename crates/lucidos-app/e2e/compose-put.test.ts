import { describe, expect, it } from 'vitest';
import { composePutCarries } from './compose-put';

const put = (text: string, selection: object | null) => JSON.stringify({ text, image_hashes: null, mode: null, selection });

describe('composePutCarries', () => {
  it('rejects the PUT that only turned the mode on, before the draft text was typed', () => {
    expect(composePutCarries(put('', { sideQuestionMode: true }), { text: 'what', sideQuestionMode: true })).toBe(false);
  });

  it('accepts the PUT that carries both the draft text and the mode', () => {
    expect(composePutCarries(put('what', { sideQuestionMode: true }), { text: 'what', sideQuestionMode: true })).toBe(true);
  });

  it('rejects a PUT with the other mode value, or no selection or body', () => {
    expect(composePutCarries(put('what', { sideQuestionMode: false }), { text: 'what', sideQuestionMode: true })).toBe(false);
    expect(composePutCarries(put('what', null), { text: 'what', sideQuestionMode: true })).toBe(false);
    expect(composePutCarries(null, { text: 'what', sideQuestionMode: true })).toBe(false);
    expect(composePutCarries('not json', { text: 'what', sideQuestionMode: true })).toBe(false);
  });
});
