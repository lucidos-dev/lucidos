// @vitest-environment jsdom
import { render } from 'preact';
import { afterEach, expect, it, vi } from 'vitest';
import { ReactionChip } from '../ReactionChip';

const host = document.createElement('div');

afterEach(() => {
  render(null, host);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('centers each pill emoji by its visible bounds without moving the count', () => {
  const measureText = vi.fn().mockReturnValue({ width: 32, fontBoundingBoxAscent: 24, fontBoundingBoxDescent: 8 });
  const fillText = vi.fn();
  vi.stubGlobal('CanvasRenderingContext2D', class {});
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (this: HTMLCanvasElement) {
    return {
      canvas: this, measureText, fillText, clearRect: vi.fn(),
      getImageData: (_x: number, _y: number, width: number, height: number) => {
        const data = new Uint8ClampedArray(width * height * 4);
        const [emoji, , baseline] = fillText.mock.lastCall!;
        const top = emoji === '❤️' ? baseline - 16 : baseline - 24;
        const bottom = baseline + 8;
        for (let y = top; y < bottom; y++) data[(y * width + 1) * 4 + 3] = 255;
        return { data };
      },
    } as unknown as CanvasRenderingContext2D;
  });
  render(<>{['❤️', '👍🏽'].map(emoji => (
    <ReactionChip key={emoji} emoji={emoji} arriving={false} leaving={false} pulse={undefined} toggles
      rows={[{ emoji, reactor: 0, reaction_event_ids: [], target: { turn_event_id: 'turn', side: 'reply' }, label: 'You', mine: true, created: '' }]}
      onToggleMine={() => {}} onDetails={() => {}} />
  ))}</>, host);
  const glyphs = [...host.querySelectorAll<HTMLElement>('.reaction-emoji')];
  expect(glyphs.map(glyph => [glyph.textContent, glyph.style.getPropertyValue('--emoji-ink-shift')])).toEqual([
    ['❤️', '-0.125em'], ['👍🏽', '0em'],
  ]);
  expect([...host.querySelectorAll('.reaction-count')].map(count => count.textContent)).toEqual(['1', '1']);
});
