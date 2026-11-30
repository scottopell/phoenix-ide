import { render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PillStrip, type PillItem } from './PillStrip';

const items: PillItem[] = [
  { key: 'one', label: 'One' },
  { key: 'two', label: 'Two' },
  { key: 'three', label: 'Three' },
];

const activeItems: PillItem[] = [
  { key: 'one', label: 'One' },
  { key: 'two', label: 'Two', active: true },
  { key: 'three', label: 'Three' },
];


function mockLayout({ activeLeft, activeWidth, stripWidth }: { activeLeft: number; activeWidth: number; stripWidth: number }) {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    if (this.id === 'pill-strip') return new DOMRect(0, 0, stripWidth, 36);
    if (this.dataset['active'] === 'true') return new DOMRect(activeLeft - document.querySelector('#pill-strip')!.scrollLeft, 0, activeWidth, 36);
    return new DOMRect();
  });
}

describe('PillStrip', () => {
  afterEach(() => { vi.restoreAllMocks(); });
  it('does not jump when the active pill is already visible', () => {
    mockLayout({ activeLeft: 40, activeWidth: 20, stripWidth: 100 });
    const { rerender } = render(<PillStrip items={items} navId="pill-strip" />);
    const strip = document.querySelector<HTMLElement>('#pill-strip')!;
    strip.scrollLeft = 30;

    rerender(<PillStrip items={activeItems} navId="pill-strip" />);

    expect(strip.scrollLeft).toBe(30);
  });

  it('scrolls horizontally to reveal an active pill outside the visible range', () => {
    mockLayout({ activeLeft: 160, activeWidth: 30, stripWidth: 100 });
    const { rerender } = render(<PillStrip items={items} navId="pill-strip" />);
    const strip = document.querySelector<HTMLElement>('#pill-strip')!;
    strip.scrollLeft = 30;

    rerender(<PillStrip items={activeItems} navId="pill-strip" />);

    expect(strip.scrollLeft).toBe(90);
  });

  it('does not scroll when no item is active', () => {
    mockLayout({ activeLeft: 160, activeWidth: 30, stripWidth: 100 });
    const { rerender } = render(<PillStrip items={items} navId="pill-strip" />);
    const strip = document.querySelector<HTMLElement>('#pill-strip')!;
    strip.scrollLeft = 45;

    rerender(<PillStrip items={[...items]} navId="pill-strip" />);

    expect(strip.scrollLeft).toBe(45);
  });
});
