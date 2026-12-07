import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import App from './App';
import { api } from './api';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it.each([false, true])('explains the transport requirement before showing the owner app (session=%s)', async authenticated => {
  vi.stubGlobal('isSecureContext', false);
  vi.spyOn(api, 'authStatus').mockResolvedValue({ auth_required: true, authenticated });
  render(<App />);
  expect(await screen.findByRole('heading', { name: 'Phoenix needs a secure connection' })).toBeInTheDocument();
  expect(screen.queryByLabelText('Password')).not.toBeInTheDocument();
});
