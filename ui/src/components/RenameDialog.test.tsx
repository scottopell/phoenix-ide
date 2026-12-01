import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useEffect, useState } from 'react';
import { RenameDialog } from './RenameDialog';
import { FocusScopeProvider, useFocusScope } from '../hooks/useFocusScope';

function ScopeCapture({ onScope }: { onScope: (scope: string | null) => void }) {
  const { activeScope } = useFocusScope();
  useEffect(() => onScope(activeScope), [activeScope, onScope]);
  return null;
}

describe('RenameDialog', () => {
  it('registers a visible rename modal as the active focus scope', async () => {
    let activeScope: string | null = null;
    render(
      <FocusScopeProvider>
        <ScopeCapture onScope={(scope) => { activeScope = scope; }} />
        <RenameDialog
          visible
          currentName="current-slug"
          onRename={vi.fn()}
          onCancel={vi.fn()}
          error={undefined}
        />
      </FocusScopeProvider>,
    );

    await waitFor(() => expect(activeScope).toBe('rename-conversation'));
  });

  it('does not render the AI generation button without an onGenerate handler', () => {
    render(
      <RenameDialog
        visible
        currentName="current-slug"
        onRename={vi.fn()}
        onCancel={vi.fn()}
        error={undefined}
      />,
    );

    expect(screen.queryByRole('button', { name: /generate with ai/i })).not.toBeInTheDocument();
  });

  it('prevents dismissing while generation is in flight', async () => {
    const onCancel = vi.fn();
    render(
      <RenameDialog
        visible
        currentName="current-slug"
        onRename={vi.fn()}
        onGenerate={() => new Promise<void>(() => {})}
        onCancel={onCancel}
        error={undefined}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /generate with ai/i }));
    fireEvent.keyDown(document, { key: 'Escape' });
    fireEvent.mouseDown(screen.getByText('Rename Conversation').closest('.modal-overlay')!);
    fireEvent.click(screen.getByText('Rename Conversation').closest('.modal-overlay')!);
    fireEvent.click(screen.getByRole('button', { name: /cancel/i }));

    expect(screen.getByRole('button', { name: /cancel/i })).toBeDisabled();
    expect(onCancel).not.toHaveBeenCalled();
  });

  it('prevents dismissing or duplicate submission while rename is in flight', async () => {
    let resolveRename!: () => void;
    const onRename = vi.fn(
      () => new Promise<void>((resolve) => {
        resolveRename = resolve;
      }),
    );
    const onCancel = vi.fn();
    render(
      <RenameDialog
        visible
        currentName="current-slug"
        onRename={onRename}
        onCancel={onCancel}
        error={undefined}
      />,
    );

    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'renamed' } });
    fireEvent.click(screen.getByRole('button', { name: /^rename$/i }));
    fireEvent.keyDown(document, { key: 'Escape' });
    fireEvent.mouseDown(screen.getByText('Rename Conversation').closest('.modal-overlay')!);
    fireEvent.click(screen.getByText('Rename Conversation').closest('.modal-overlay')!);
    fireEvent.submit(screen.getByRole('button', { name: /^rename$/i }).closest('form')!);

    expect(onRename).toHaveBeenCalledOnce();
    expect(onCancel).not.toHaveBeenCalled();
    expect(screen.getByRole('textbox')).toBeDisabled();
    expect(screen.getByRole('button', { name: /^rename$/i })).toBeDisabled();
    expect(screen.getByRole('button', { name: /cancel/i })).toBeDisabled();

    resolveRename();
    await waitFor(() => expect(screen.getByRole('textbox')).not.toBeDisabled());
  });

  it('applies an optional input length bound', () => {
    render(
      <RenameDialog
        visible
        currentName="current-slug"
        onRename={vi.fn()}
        onCancel={vi.fn()}
        error={undefined}
        maxLength={200}
      />,
    );

    expect(screen.getByRole('textbox')).toHaveAttribute('maxlength', '200');
  });

  it('renders the AI generation button and shows in-flight state', async () => {
    let resolveGenerate!: () => void;
    const onGenerate = vi.fn(
      () => new Promise<void>((resolve) => {
        resolveGenerate = resolve;
      }),
    );

    render(
      <RenameDialog
        visible
        currentName="current-slug"
        onRename={vi.fn()}
        onGenerate={onGenerate}
        onCancel={vi.fn()}
        error={undefined}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /generate with ai/i }));

    expect(onGenerate).toHaveBeenCalledOnce();
    expect(screen.getByRole('button', { name: /generating/i })).toBeDisabled();
    expect(screen.getByRole('button', { name: /rename/i })).toBeDisabled();
    expect(screen.getByRole('textbox')).toBeDisabled();

    resolveGenerate();
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: /generating/i })).not.toBeInTheDocument();
    });
  });

  it('surfaces generation failure through the existing error area without closing', async () => {
    function Harness() {
      const [error, setError] = useState<string | undefined>();
      return (
        <RenameDialog
          visible
          currentName="current-slug"
          onRename={vi.fn()}
          onGenerate={async () => {
            setError('Failed to generate name');
            throw new Error('Failed to generate name');
          }}
          onCancel={vi.fn()}
          error={error}
        />
      );
    }

    render(<Harness />);
    fireEvent.click(screen.getByRole('button', { name: /generate with ai/i }));

    expect(await screen.findByText('Failed to generate name')).toBeInTheDocument();
    expect(screen.getByRole('dialog', { hidden: true })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /generate with ai/i })).not.toBeDisabled();
  });
});
