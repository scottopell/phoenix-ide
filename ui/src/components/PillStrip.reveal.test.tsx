import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PillStrip } from './PillStrip';

// A 390px strip; each pill is 100px wide and laid out at 110px steps.
const WIDTH = 390;
let scrolled = 0;
let padding = 0;
afterEach(() => { vi.restoreAllMocks(); scrolled = 0; padding = 0; document.documentElement.dir = ''; });

function mount(pinnedIndex: number | null, activeIndex: number, direction: 'ltr' | 'rtl' = 'ltr') {
  const computed = window.getComputedStyle.bind(window);
  vi.spyOn(window, 'getComputedStyle').mockImplementation((element) =>
    element.id === 'bar' ? { direction, paddingLeft: `${padding}px`, paddingRight: `${padding}px` } as CSSStyleDeclaration : computed(element));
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
  const strip = (pinnedAt: number | null) => <PillStrip navId="bar" items={Array.from({ length: 20 }, (_, index) => ({
    key: `p${index}`, label: `p${index}`, active: index === activeIndex, pinned: index === pinnedAt, onClick: vi.fn(),
  }))} />;
  const { rerender } = render(strip(pinnedIndex));
  return (pinnedAt: number | null) => rerender(strip(pinnedAt));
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

  it('reveals the current pill when it stops being pinned', () => {
    scrolled = 24;
    const pin = mount(10, 10);
    expect(scrolled).toBe(24);
    pin(null);
    expect(scrolled).toBe(1100 + 100 - WIDTH);
  });

  it('clears the current pill when another becomes pinned', () => {
    const pin = mount(null, 10);
    expect(scrolled).toBe(1100 + 100 - WIDTH);
    pin(15);
    expect(scrolled).toBe(1100 + 100 - (WIDTH - 140));
  });

  it('clears the current pill when one commit swaps the pinned question', () => {
    scrolled = 900;
    const pin = mount(5, 10);
    expect(scrolled).toBe(900);
    pin(15);
    expect(scrolled).toBe(1100 + 100 - (WIDTH - 140));
  });

  it('reveals the current question when one commit pins another instead', () => {
    scrolled = 24;
    const pin = mount(10, 10);
    expect(scrolled).toBe(24);
    pin(15);
    expect(scrolled).toBe(1100 + 100 - (WIDTH - 140));
  });

  it('does not scroll for an unrelated update', () => {
    const pin = mount(15, 10);
    scrolled = 0;
    pin(15);
    expect(scrolled).toBe(0);
  });

  it('keeps the current pill inside the strip padding', () => {
    padding = 44;
    mount(null, 10);
    expect(scrolled).toBe(1100 + 100 - (WIDTH - 44));
  });

  it.each([[true, 1100 + 100 - (WIDTH - 140)], [false, 0]])('clears the pinned pill only for keyboard focus (%s)', (visible, expected) => {
    mount(15, 0);
    expect(scrolled).toBe(0);
    vi.spyOn(HTMLElement.prototype, 'matches').mockReturnValue(visible);
    fireEvent.focus(screen.getAllByRole('button')[10]!);
    expect(scrolled).toBe(expected);
  });
});
