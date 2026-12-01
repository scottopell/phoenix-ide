import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { ProductConversationListSnapshot } from '../conversation/productConversationList';

const mocks = vi.hoisted(() => ({ refresh: vi.fn() }));
vi.mock('../conversation/productConversationList', () => ({ refreshProductConversationList: mocks.refresh }));
import { ListRefreshNotice } from './ListRefreshNotice';

const list = (overrides: Partial<ProductConversationListSnapshot> = {}): ProductConversationListSnapshot => ({
  rows: [], coordinator: null, error: 'offline', fresh: true, fromCache: false,
  historyCount: 1, historyLoaded: false, historyFresh: false, ...overrides,
});
afterEach(() => mocks.refresh.mockReset());

it.each([
  [{}, false, 'Showing last loaded conversations — offline'],
  [{ fromCache: true }, false, 'Showing cached conversations — offline'],
  [{ fresh: false }, false, 'Unable to load conversations — offline'],
  [{}, true, 'Unable to load closed conversations — offline'],
  [{ historyLoaded: true }, true, 'Showing last loaded conversations — offline'],
] as const)('says what the list shows (%o, History %s)', (overrides, showsHistory, text) => {
  render(<ListRefreshNotice list={list(overrides)} showsHistory={showsHistory} />);
  expect(screen.getByRole('status')).toHaveTextContent(text);
});

it('keeps one status region and a focused Retry through a retry', async () => {
  let finish!: () => void;
  mocks.refresh.mockReturnValue(new Promise<void>((resolve) => { finish = resolve; }));
  const { rerender } = render(<ListRefreshNotice list={list({ error: null })} showsHistory={false} />);
  const region = screen.getByRole('status');
  expect(region).toBeEmptyDOMElement();

  rerender(<ListRefreshNotice list={list()} showsHistory={false} />);
  const retry = screen.getByRole('button', { name: 'Retry' });
  retry.focus();
  fireEvent.click(retry);
  rerender(<ListRefreshNotice list={list({ error: null })} showsHistory={false} />);
  expect(screen.getByRole('status')).toBe(region);
  expect(region).toHaveTextContent('Retrying…');
  expect(retry).toHaveFocus();
  expect(retry).toHaveAttribute('aria-disabled', 'true');
  fireEvent.click(retry);
  expect(mocks.refresh).toHaveBeenCalledTimes(1);

  await act(async () => finish());
  expect(screen.getByRole('status')).toBe(region);
  expect(region).toBeEmptyDOMElement();
});
