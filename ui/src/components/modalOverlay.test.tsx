import { readFileSync } from 'node:fs';
import { render } from '@testing-library/react';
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
    ['rename', <RenameDialog visible currentName="n" error={undefined} onRename={vi.fn()} onCancel={vi.fn()} />],
    ['first task', <FirstTaskWelcome visible onClose={vi.fn()} />],
  ])('%s', (_name, dialog) => {
    render(<FocusScopeProvider>{dialog}</FocusScopeProvider>);
    const overlay = document.querySelector('.modal')!.parentElement!;
    expect(getComputedStyle(overlay).position).toBe('fixed');
  });
});
