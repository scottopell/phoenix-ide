import { beforeEach, describe, expect, it, vi } from 'vitest';

const escape = (init: { isComposing?: boolean } = {}) => {
  const event = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
  Object.defineProperty(event, 'isComposing', { value: init.isComposing ?? false });
  document.body.dispatchEvent(event);
  return event;
};

beforeEach(() => { vi.resetModules(); });

describe('topmost Escape', () => {
  it('runs ahead of a capture listener added after the keyboard router module, before the owner loads', async () => {
    const other = vi.fn();
    await import('./useFocusScope');
    window.addEventListener('keydown', other, true);
    try {
      const { claimTopmostEscape } = await import('./topmostEscape');
      const owner = vi.fn();
      const release = claimTopmostEscape(owner);
      expect(escape().defaultPrevented).toBe(true);
      expect(owner).toHaveBeenCalledTimes(1);
      expect(other).not.toHaveBeenCalled();
      release();
      expect(escape().defaultPrevented).toBe(false);
      expect(other).toHaveBeenCalledTimes(1);
    } finally {
      window.removeEventListener('keydown', other, true);
    }
  });

  it('leaves the Escape that cancels an input method composition alone', async () => {
    const { claimTopmostEscape } = await import('./topmostEscape');
    const owner = vi.fn();
    const release = claimTopmostEscape(owner);
    expect(escape({ isComposing: true }).defaultPrevented).toBe(false);
    expect(owner).not.toHaveBeenCalled();
    release();
  });

  it.each([
    ['the later claim first', ['second', 'first']],
    ['the earlier claim first', ['first', 'second']],
  ] as const)('gives Escape to the latest remaining claim, releasing %s', async (_, order) => {
    const { claimTopmostEscape } = await import('./topmostEscape');
    const owners = { first: vi.fn(), second: vi.fn() };
    const release = { first: claimTopmostEscape(owners.first), second: claimTopmostEscape(owners.second) };
    escape();
    expect([owners.first.mock.calls.length, owners.second.mock.calls.length]).toEqual([0, 1]);
    release[order[0]]();
    escape();
    const remaining = order[1];
    expect(owners[remaining].mock.calls.length).toBe(remaining === 'second' ? 2 : 1);
    release[order[1]]();
    expect(escape().defaultPrevented).toBe(false);
  });

  it('keeps a second claim made with the same handler when the first is released', async () => {
    const { claimTopmostEscape } = await import('./topmostEscape');
    const owner = vi.fn();
    const releaseFirst = claimTopmostEscape(owner);
    const releaseSecond = claimTopmostEscape(owner);
    releaseFirst();
    releaseFirst();
    escape();
    expect(owner).toHaveBeenCalledTimes(1);
    releaseSecond();
    expect(escape().defaultPrevented).toBe(false);
  });
});
