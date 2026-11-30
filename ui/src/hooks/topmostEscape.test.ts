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

  it('is not released by an owner that has already been replaced', async () => {
    const { claimTopmostEscape } = await import('./topmostEscape');
    const second = vi.fn();
    const releaseFirst = claimTopmostEscape(vi.fn());
    const releaseSecond = claimTopmostEscape(second);
    releaseFirst();
    escape();
    expect(second).toHaveBeenCalledTimes(1);
    releaseSecond();
  });
});
