import { describe, expect, it } from 'vitest';
import { layOutMarginItems, type MarginItem } from './annotationMarginLayout';

const item = (number: number, top: number, height = 60): MarginItem => ({ ids: [`n${number}`], number, top, height });
const lay = (items: MarginItem[], height = 1000) => layOutMarginItems(items, height).map(({ number, top }) => [number, top]);

describe('layOutMarginItems', () => {
  it('places nothing when there is nothing', () => expect(lay([])).toEqual([]));
  it('aligns items that do not collide', () => expect(lay([item(1, 10), item(2, 300)])).toEqual([[1, 10], [2, 300]]));
  it('orders by passage, then number', () => expect(lay([item(3, 100), item(2, 100), item(1, 500)])).toEqual([[2, 100], [3, 168], [1, 500]]));
  it('keeps an exact 8px gap and moves nothing that already has it', () => {
    expect(lay([item(1, 0), item(2, 68)])).toEqual([[1, 0], [2, 68]]);
    expect(lay([item(1, 0), item(2, 67)])).toEqual([[1, 0], [2, 68]]);
  });
  it('pushes a chain down', () => expect(lay([item(1, 100), item(2, 110), item(3, 120)])).toEqual([[1, 100], [2, 168], [3, 236]]));
  it('pushes a chain up from the bottom', () => expect(lay([item(1, 700), item(2, 950), item(3, 960)], 1000)).toEqual([[1, 700], [2, 872], [3, 940]]));
  it('clamps a single item to the layer', () => {
    expect(lay([item(1, 990)], 1000)).toEqual([[1, 940]]);
    expect(lay([item(1, -5)], 1000)).toEqual([[1, 0]]);
  });
  it('fits exactly', () => expect(lay([item(1, 90), item(2, 90)], 128)).toEqual([[1, 0], [2, 68]]));
  it('omits from the end what cannot fit', () => expect(lay([item(1, 5), item(2, 6), item(3, 7)], 135)).toEqual([[1, 5], [2, 73]]));
  it('places nothing in a layer shorter than an item', () => expect(lay([item(1, 0)], 59)).toEqual([]));
  it('never overlaps or leaves the layer, for items of mixed height', () => {
    let seed = 7;
    const random = (limit: number) => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed % limit; };
    for (let run = 0; run < 300; run++) {
      const items = Array.from({ length: random(12) }, (_, index) => item(index + 1, random(900) - 50, 44 + random(120)));
      const height = 100 + random(800);
      const placed = layOutMarginItems(items, height);
      placed.forEach((current, index) => {
        expect(current.top).toBeGreaterThanOrEqual(0);
        expect(current.top + current.height).toBeLessThanOrEqual(height);
        if (index) expect(current.top).toBeGreaterThanOrEqual(placed[index - 1]!.top + placed[index - 1]!.height + 8);
      });
    }
  });
  it('does not modify its input', () => {
    const items = [item(1, 0), item(2, 0)];
    layOutMarginItems(items, 500);
    expect(items.map(({ top }) => top)).toEqual([0, 0]);
  });
});
