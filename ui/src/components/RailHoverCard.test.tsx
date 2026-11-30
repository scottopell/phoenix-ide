import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ConversationNavItem } from './conversationNavItems';
import { ConversationRail } from './ConversationRail';

const onSelect = vi.fn();
const item = (key: string, kind: 'prompt' | 'prose' | 'boundary', extra: Partial<ConversationNavItem> = {}): ConversationNavItem => ({
  key, text: `text ${key}`, originLabel: undefined, origin: kind === 'prose' ? 'Assistant' : kind === 'prompt' ? 'User · API' : undefined,
  accessible: { kind: 'name', name: `name ${key}` }, className: undefined, active: false, unitIndex: 0, onSelect,
  ...(kind === 'prose' ? { kind, followsUnlistedInput: false } : { kind }), ...extra,
} as ConversationNavItem);
const ITEMS = [item('p1', 'prompt', { originLabel: 'From conversation', origin: 'From conversation', text: 'edit __init__.py' }), item('r1', 'prose'), item('r2', 'prose'), item('b1', 'boundary'), item('r3', 'prose')];

function Harness({ items = ITEMS }: { items?: ConversationNavItem[] }) {
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  return <ConversationRail items={items} expandedReplies={expanded} onExpandedRepliesChange={setExpanded} />;
}
const row = (key: string) => document.querySelector<HTMLElement>(`[data-row-key="${key}"]`)!;
const card = () => screen.queryByRole('tooltip');
const wait = (ms: number) => act(() => { vi.advanceTimersByTime(ms); });
const enter = (key: string, pointerType = 'mouse') => fireEvent.pointerEnter(row(key), { pointerType });
const show = (key: string) => { enter(key); wait(400); };
const keyboardFocus = (key: string, visible = true) => {
  const matches = HTMLElement.prototype.matches;
  vi.spyOn(row(key), 'matches').mockImplementation(function (this: HTMLElement, selector: string) {
    return selector === ':focus-visible' ? visible : matches.call(this, selector);
  });
  act(() => row(key).focus());
};

beforeEach(() => { vi.useFakeTimers(); onSelect.mockClear(); });
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

describe('rail hover card', () => {
  it('opens after a delay and describes its row', () => {
    render(<Harness />);
    enter('r2');
    wait(200);
    expect(card()).toBeNull();
    wait(200);
    expect(card()!.id).not.toBe('');
    expect(row('r2')).toHaveAttribute('aria-describedby', card()!.id);
    expect(document.querySelectorAll('[aria-describedby]')).toHaveLength(1);
    expect(card()!.contains(document.activeElement)).toBe(false);
  });

  it.each([
    ['r2', ['edit __init__.py', 'text r2', 'Assistant']],
    ['earlier:r1', ['edit __init__.py', '1 earlier reply']],
    ['p1', ['edit __init__.py', 'From conversation']],
    ['b1', ['text b1']],
    ['r3', ['text r3', 'Assistant']],
  ])('shows prompt, text and origin for %s', (key, expected) => {
    render(<Harness />);
    show(key);
    expect(Array.from(card()!.children, (child) => child.textContent)).toEqual(expected);
  });

  it('never opens for touch, and not for a pointer that only passes', () => {
    render(<Harness />);
    enter('r2', 'touch');
    wait(1000);
    expect(card()).toBeNull();
    enter('r2');
    wait(100);
    fireEvent.pointerLeave(row('r2'));
    wait(1000);
    expect(card()).toBeNull();
  });

  it('stays while the pointer is on the card and closes when it leaves', () => {
    render(<Harness />);
    show('r2');
    fireEvent.pointerLeave(row('r2'));
    wait(100);
    fireEvent.pointerEnter(card()!);
    wait(1000);
    expect(card()).not.toBeNull();
    fireEvent.pointerLeave(card()!);
    wait(1000);
    expect(card()).toBeNull();
  });

  it('opens on keyboard-visible focus only, and closes on blur', () => {
    render(<Harness />);
    keyboardFocus('r2', false);
    wait(1000);
    expect(card()).toBeNull();
    act(() => row('r2').blur());
    keyboardFocus('p1');
    wait(400);
    expect(card()).not.toBeNull();
    expect(document.activeElement).toBe(row('p1'));
    act(() => row('p1').blur());
    expect(card()).toBeNull();
  });

  it('consumes only the Escape that dismisses it', () => {
    const appEscape = vi.fn();
    window.addEventListener('keydown', appEscape);
    try {
      render(<Harness />);
      show('r2');
      fireEvent.keyDown(document.body, { key: 'a' });
      expect(appEscape).toHaveBeenCalledTimes(1);
      fireEvent.keyDown(document.body, { key: 'Escape' });
      expect(card()).toBeNull();
      expect(appEscape).toHaveBeenCalledTimes(1);
      fireEvent.keyDown(document.body, { key: 'Escape' });
      expect(appEscape).toHaveBeenCalledTimes(2);
    } finally {
      window.removeEventListener('keydown', appEscape);
    }
  });

  it('closes on rail scroll and press, and the pressed row still works', () => {
    render(<Harness />);
    show('r2');
    fireEvent.scroll(document.querySelector('#conversation-nav-trail')!);
    expect(card()).toBeNull();
    show('r2');
    fireEvent.pointerDown(row('r2'));
    expect(card()).toBeNull();
    fireEvent.click(row('r2'));
    expect(onSelect).toHaveBeenCalledTimes(1);
  });

  it('is dropped with its row', () => {
    const { rerender } = render(<Harness />);
    show('r3');
    rerender(<Harness items={ITEMS.slice(0, 3)} />);
    expect(card()).toBeNull();
  });

  it('closes when the rail unmounts while opening', () => {
    const { unmount } = render(<Harness />);
    enter('r2');
    unmount();
    wait(1000);
    expect(card()).toBeNull();
  });
});

describe('rail rows', () => {
  it('show text alone and keep origin and state in their accessible attributes', () => {
    render(<Harness />);
    expect(row('p1').textContent).toBe('edit __init__.py');
    expect(row('p1')).toHaveAccessibleName('name p1');
    expect(row('p1')).not.toHaveAttribute('title');
    const count = row('earlier:r1');
    expect(count.textContent).toBe('1 earlier');
    expect(count).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(count);
    expect(count).toHaveAttribute('aria-expanded', 'true');
  });
});
