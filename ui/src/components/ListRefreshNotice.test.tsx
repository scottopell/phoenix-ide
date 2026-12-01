import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { ProductConversationListSnapshot } from '../conversation/productConversationList';

const mocks = vi.hoisted(() => ({ retry: vi.fn() }));
vi.mock('../conversation/productConversationList', () => ({ retryProductConversationList: mocks.retry }));
import { ListRefreshNotice } from './ListRefreshNotice';

const list = (overrides: Partial<ProductConversationListSnapshot> = {}): ProductConversationListSnapshot => ({
  rows: [], coordinator: null, error: 'offline', retrying: false, retryOutcome: null, fresh: true, fromCache: false,
  historyCount: 1, historyLoaded: false, historyFresh: false, ...overrides,
});
afterEach(() => mocks.retry.mockReset());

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

it('keeps its region, text and focused Retry while retrying', () => {
  const { container, rerender } = render(<ListRefreshNotice list={list({ error: null })} showsHistory={false} />);
  const region = screen.getByRole('status');
  expect(region).toBeEmptyDOMElement();
  expect(container.querySelector('.list-refresh-notice')).toBeNull();

  rerender(<ListRefreshNotice list={list()} showsHistory={false} />);
  const retry = screen.getByRole('button', { name: 'Retry' });
  expect(region).not.toContainElement(retry);
  retry.focus();
  fireEvent.click(retry);
  expect(mocks.retry).toHaveBeenCalledTimes(1);
  const text = region.textContent;
  rerender(<ListRefreshNotice list={list({ retrying: true })} showsHistory={false} />);
  expect(screen.getByRole('status')).toBe(region);
  expect(region.textContent).toBe(text);
  expect(retry).toHaveFocus();
  expect(retry).toHaveTextContent('Retrying…');
  expect(retry).toHaveAttribute('aria-disabled', 'true');

  rerender(<ListRefreshNotice list={list({ error: null })} showsHistory={false} />);
  expect(screen.getByRole('status')).toBe(region);
  expect(region).toBeEmptyDOMElement();
});

it('announces how a requested retry ended, the same failure twice included', () => {
  const { rerender } = render(<ListRefreshNotice list={list({ retryOutcome: { succeeded: false, attempt: 1 } })} showsHistory={false} />);
  const first = screen.getByText('Retry failed.');
  expect(screen.getByRole('status')).toContainElement(first);
  rerender(<ListRefreshNotice list={list({ retryOutcome: { succeeded: false, attempt: 2 } })} showsHistory={false} />);
  expect(screen.getByText('Retry failed.')).not.toBe(first);
  rerender(<ListRefreshNotice list={list({ error: null, retryOutcome: { succeeded: true, attempt: 3 } })} showsHistory={false} />);
  expect(screen.getByRole('status')).toHaveTextContent(/^Conversations refreshed\.$/);
  rerender(<ListRefreshNotice list={list({ error: null })} showsHistory={false} />);
  expect(screen.getByRole('status')).toBeEmptyDOMElement();
});
