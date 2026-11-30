import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PillStrip } from './PillStrip';

// A 390px strip; each pill is 100px wide and laid out at 110px steps.
const WIDTH = 390;
let scrolled = 0;
afterEach(() => { vi.restoreAllMocks(); scrolled = 0; document.documentElement.dir = ''; });

function mount(pinnedIndex: number | null, activeIndex: number, direction: 'ltr' | 'rtl' = 'ltr') {
  const computed = window.getComputedStyle.bind(window);
  vi.spyOn(window, 'getComputedStyle').mockImplementation((element) =>
    element.id === 'bar' ? { direction } as CSSStyleDeclaration : computed(element));
  vi.spyOn(HTMLElement.prototype, 'scrollLeft', 'get').mockImplementation(() => scrolled);
  vi.spyOn(HTMLElement.prototype, 'scrollLeft', 'set').mockImplementation((value: number) => { scrolled = value; });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    if (this.id === 'bar') return new DOMRect(0, 0, WIDTH, 36);
    if (this.classList.contains('pill-pinned')) return new DOMRect(0, 0, 140, 36);
    const at = Number(this.dataset['index']) * 110;
    return new DOMRect((direction === 'rtl' ? WIDTH - 100 - at : at) - scrolled, 0, 100, 36);
  });
  // The pinned pill is its own offset parent, so its offset says nothing.
  vi.spyOn(HTMLElement.prototype, 'offsetLeft', 'get').mockReturnValue(8);
  const items = Array.from({ length: 20 }, (_, index) => ({
    key: `p${index}`, label: `p${index}`, active: index === activeIndex, pinned: index === pinnedIndex, onClick: vi.fn(),
  }));
  render(<PillStrip items={items} navId="bar" />);
}

describe('PillStrip reveal', () => {
  it('leaves the strip where it is when the pinned pill becomes active', () => {
    scrolled = 2062;
    mount(10, 10);
    expect(scrolled).toBe(2062);
  });

  it('scrolls an active pill to the strip end', () => {
    mount(null, 10);
    expect(scrolled).toBe(1100 + 100 - WIDTH);
  });

  it('clears a pinned pill that follows the active one', () => {
    mount(15, 10);
    expect(scrolled).toBe(1100 + 100 - (WIDTH - 140));
  });

  it('clears a pinned pill that precedes the active one', () => {
    scrolled = 1300;
    mount(5, 10);
    expect(scrolled).toBe(1100 - 140);
  });

  it('mirrors both cases right to left', () => {
    mount(15, 10, 'rtl');
    expect(scrolled).toBe(WIDTH - 100 - 1100 - 140);
  });

  it('mirrors a preceding pinned pill right to left', () => {
    scrolled = -1300;
    mount(5, 10, 'rtl');
    expect(scrolled).toBe(WIDTH - 1100 - (WIDTH - 140));
  });

  it.each([[true, 1100 + 100 - (WIDTH - 140)], [false, 0]])('clears the pinned pill only for keyboard focus (%s)', (visible, expected) => {
    mount(15, 0);
    expect(scrolled).toBe(0);
    vi.spyOn(HTMLElement.prototype, 'matches').mockReturnValue(visible);
    fireEvent.focus(screen.getAllByRole('button')[10]!);
    expect(scrolled).toBe(expected);
  });
});
