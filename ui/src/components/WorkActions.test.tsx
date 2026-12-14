import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { WorkControlBar } from './WorkActions';
import { api } from '../api';
import { ViewerSlotProvider } from '../contexts/ViewerSlotContext';

vi.mock('../api', () => ({
  api: {
    abandonTask: vi.fn().mockResolvedValue({ success: true }),
    markMerged: vi.fn().mockResolvedValue({ success: true }),
    getProductConversationSnapshot: vi.fn().mockResolvedValue({ ordinary_lifecycle: 'open' }),
  },
}));

function renderBar(props: Partial<React.ComponentProps<typeof WorkControlBar>> = {}) {
  return render(
    <MemoryRouter>
      <ViewerSlotProvider browserSessionActive={false}>
        <WorkControlBar
          conversationId="conv-work-actions"
          convModeLabel="Work"
          phaseType="idle"
          continuedInConvId={null}
          {...props}
        />
      </ViewerSlotProvider>
    </MemoryRouter>,
  );
}

let compactLayout = false;

beforeEach(() => {
  vi.clearAllMocks();
  compactLayout = false;
  Object.defineProperty(window, 'matchMedia', {
    writable: true,
    value: vi.fn().mockImplementation((query: string) => ({
      matches: compactLayout && query === '(max-width: 1024px)',
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  });
});

describe('WorkControlBar', () => {
  it('shows one lifecycle Close action and no Git controls in eligible work phases', () => {
    renderBar();
    expect(screen.queryByTestId('view-diff-button')).not.toBeInTheDocument();
    expect(screen.getByTestId('clean-up-button')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Close conversation' })).toHaveLength(1);
    expect(screen.queryByText(/PR|GitHub|branch/i)).not.toBeInTheDocument();
  });

  it('keeps continued-work close suppression and hides outside Work/Branch disposable phases', () => {
    const { rerender } = renderBar({ continuedInConvId: 'conv-next' });
    expect(screen.getByText('Continued elsewhere')).toBeInTheDocument();
    expect(screen.queryByTestId('clean-up-button')).not.toBeInTheDocument();
    rerender(
      <MemoryRouter>
        <ViewerSlotProvider browserSessionActive={false}>
          <WorkControlBar conversationId="conv-work-actions" convModeLabel="Direct" phaseType="running" continuedInConvId={null} />
        </ViewerSlotProvider>
      </MemoryRouter>,
    );
    expect(screen.queryByTestId('desktop-work-controls')).not.toBeInTheDocument();
  });

  it('renders the mobile status/details and Close controls', () => {
    compactLayout = true;
    renderBar();
    expect(screen.getByTestId('mobile-work-fallback')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Review workspace changes' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Close conversation' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Work status details' }));
    expect(screen.getByRole('status')).toHaveTextContent('Exact blockers remain visible');
  });

  it('keeps Close in the mobile overflow and restores trigger focus on Escape', () => {
    compactLayout = true;
    renderBar();
    const trigger = screen.getByRole('button', { name: 'More work actions' });
    fireEvent.click(trigger);
    expect(screen.getByLabelText('More work actions', { selector: 'div' }))
      .toHaveTextContent('Close conversation');
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByLabelText('More work actions', { selector: 'div' })).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });

  it('surfaces exact Close blockers and allows an explicit retry', async () => {
    vi.mocked(api.abandonTask)
      .mockRejectedValueOnce(new Error('Close blocked: ignored target/ (4 entries, 120 bytes). Resolve blockers, then retry Close.'))
      .mockResolvedValueOnce({ success: true });
    renderBar({ phaseType: 'error' });
    fireEvent.click(screen.getByTestId('abandon-button'));
    expect(await screen.findByRole('alert')).toHaveTextContent('ignored target/ (4 entries, 120 bytes)');
    fireEvent.click(screen.getByTestId('abandon-button'));
    await waitFor(() => expect(api.abandonTask).toHaveBeenCalledTimes(2));
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('keeps Close diagnostics visible after a late failure even if the action becomes hidden', async () => {
    let rejectClose!: (reason: Error) => void;
    vi.mocked(api.markMerged).mockReturnValueOnce(new Promise((_, reject) => { rejectClose = reject; }));
    const { rerender } = renderBar();
    fireEvent.click(screen.getByTestId('clean-up-button'));
    await waitFor(() => expect(api.markMerged).toHaveBeenCalledTimes(1));
    rerender(
      <MemoryRouter>
        <ViewerSlotProvider browserSessionActive={false}>
          <WorkControlBar conversationId="conv-work-actions" convModeLabel="Work" phaseType="running" continuedInConvId={null} />
        </ViewerSlotProvider>
      </MemoryRouter>,
    );
    rejectClose(new Error('Close failed after phase changed'));
    expect(await screen.findByRole('alert')).toHaveTextContent('Close failed after phase changed');
  });
});
