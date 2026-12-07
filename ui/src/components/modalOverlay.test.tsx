import { readFileSync } from 'node:fs';
import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { FocusScopeProvider } from '../hooks/useFocusScope';
import { ConfirmDialog } from './ConfirmDialog';
import { FirstTaskWelcome } from './FirstTaskWelcome';
import { RenameDialog } from './RenameDialog';

describe('dialogs cover the page', () => {
  const style = document.createElement('style');
  beforeEach(() => {
    const css = readFileSync('src/index.css', 'utf8');
    style.textContent = css.match(/^\.modal-overlay \{[^}]*\}/m)?.[0] ?? '';
    document.head.append(style);
  });
  afterEach(() => style.remove());

  it.each([
    ['confirm', <ConfirmDialog visible title="t" message="m" onConfirm={vi.fn()} onCancel={vi.fn()} />],
    ['first task', <FirstTaskWelcome visible onClose={vi.fn()} />],
  ])('%s', (_name, dialog) => {
    render(<FocusScopeProvider>{dialog}</FocusScopeProvider>);
    const overlay = document.querySelector('.modal')!.parentElement!;
    const { position, inset, zIndex } = getComputedStyle(overlay);
    expect({ position, inset, zIndex }).toEqual({ position: 'fixed', inset: '0', zIndex: '200' });
  });

  it('the question panel is raised while it holds a dialog', () => {
    const css = readFileSync('src/components/QuestionPanel.css', 'utf8');
    expect(css).toMatch(/^\.question-panel:has\(\.modal-overlay\) \{\s*z-index: 200;/m);
  });

  it('a text selection dragged out of the rename field does not cancel', () => {
    const onCancel = vi.fn();
    render(
      <FocusScopeProvider>
        <RenameDialog visible currentName="n" error={undefined} onRename={vi.fn()} onCancel={onCancel} />
      </FocusScopeProvider>,
    );
    const dialog = screen.getByRole('dialog', { name: 'Rename Conversation' });
    const field = screen.getByRole('textbox', { name: 'Conversation title' });
    expect(dialog.parentElement).toBe(document.body);
    expect(field).toHaveFocus();
    fireEvent.mouseDown(field);
    fireEvent.click(dialog);
    expect(onCancel).not.toHaveBeenCalled();
    fireEvent.mouseDown(dialog);
    expect(onCancel).toHaveBeenCalledOnce();
  });
});
