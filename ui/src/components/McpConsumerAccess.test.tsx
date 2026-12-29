import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { McpConsumerAccess } from './McpConsumerAccess';

afterEach(() => vi.unstubAllGlobals());

it('requests the exact named operation without adding a login or approval action', async () => {
  const fetch = vi.fn(async () => Response.json({
    status: 'access_expired_renewal_unverified',
    message: 'Saved access expired. Automatic renewal isn’t verified for this consumer.',
    saved_expiry: 'expired',
  }));
  vi.stubGlobal('fetch', fetch);
  render(<McpConsumerAccess />);
  expect(fetch).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText('Check local tool access'));
  fireEvent.change(screen.getByLabelText('Consumer'), { target: { value: 'named' } });
  fireEvent.change(screen.getByLabelText('Coordinator product ID'), { target: { value: 'helper-fixture' } });
  fireEvent.change(screen.getByLabelText('Connection name'), { target: { value: 'calendar' } });
  fireEvent.change(screen.getByLabelText('Tool name'), { target: { value: 'list_events' } });
  fireEvent.click(screen.getByRole('button', { name: 'Check access' }));
  expect(await screen.findByText(/Automatic renewal isn’t verified/)).toBeVisible();
  expect(screen.getByText('Saved login: expired.')).toBeVisible();
  expect(fetch).toHaveBeenCalledExactlyOnceWith(
    '/api/mcp/status?consumer_slot=calendar&consumer_tool=list_events&consumer_product=helper-fixture',
    expect.objectContaining({ cache: 'no-store' }),
  );
  expect(screen.queryByRole('button', { name: /sign in|approve/i })).not.toBeInTheDocument();
});
