import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { Link, MemoryRouter, useLocation } from 'react-router-dom';
import { ConversationTrailButtons } from './ConversationTrailButtons';
import { ConfirmDialog } from './ConfirmDialog';
import { FocusScopeProvider } from '../hooks';
import { useConversationTrailRouting } from '../hooks/useConversationTrailRouting';
import { resetConversationTrailForTests } from '../conversation/conversationTrail';

function Harness() {
  useConversationTrailRouting();
  const { pathname } = useLocation();
  return (
    <>
      <output>{pathname}</output>
      {['a', 'b', 'c'].map((slug) => <Link key={slug} to={`/c/${slug}`}>{slug}</Link>)}
      <textarea aria-label="composer" />
      <div className="xterm"><textarea aria-label="terminal" /></div>
      <ConversationTrailButtons nameOf={(chat) => (chat.kind === 'ember' ? 'Ember' : `Chat ${chat.reference}`)} />
    </>
  );
}

const path = () => screen.getByRole('status').textContent;
const button = (name: RegExp) => screen.getByRole<HTMLButtonElement>('button', { name });
const setPlatform = (platform: string) => vi.spyOn(navigator, 'platform', 'get').mockReturnValue(platform);

describe('ConversationTrailButtons', () => {
  beforeEach(() => {
    sessionStorage.clear();
    resetConversationTrailForTests();
    setPlatform('MacIntel');
    render(<MemoryRouter initialEntries={['/c/a']}><Harness /></MemoryRouter>);
  });
  afterEach(() => vi.restoreAllMocks());

  it('goes back repeatedly and forward again', () => {
    expect(button(/^Back/).disabled).toBe(true);
    fireEvent.click(screen.getByText('b'));
    fireEvent.click(screen.getByText('c'));
    expect(button(/^Back/).title).toBe('Back to Chat b (Cmd+[)');
    fireEvent.click(button(/^Back/));
    fireEvent.click(button(/^Back/));
    expect(path()).toBe('/c/a');
    expect(button(/^Back/).disabled).toBe(true);
    fireEvent.click(button(/^Forward/));
    expect(path()).toBe('/c/b');
  });

  it('answers the shortcut while typing', () => {
    fireEvent.click(screen.getByText('b'));
    const composer = screen.getByLabelText('composer');
    expect(fireEvent.keyDown(composer, { key: '[', metaKey: true })).toBe(false);
    expect(path()).toBe('/c/a');
    fireEvent.keyDown(composer, { key: ']', metaKey: true });
    expect(path()).toBe('/c/b');
    fireEvent.keyDown(composer, { key: '[', ctrlKey: true });
    expect(path()).toBe('/c/b');
  });

  it.each([
    ['a confirm dialog', <ConfirmDialog key="d" visible title="Discard?" message="" onConfirm={() => {}} onCancel={() => {}} />],
    ['an element marked modal', <div key="d" role="dialog" aria-modal="true" />],
  ])('ignores the shortcut while %s is open', (_name, dialog) => {
    fireEvent.click(screen.getByText('b'));
    const { unmount } = render(<FocusScopeProvider>{dialog}</FocusScopeProvider>);
    expect(fireEvent.keyDown(document.body, { key: '[', metaKey: true })).toBe(true);
    expect(path()).toBe('/c/b');
    unmount();
    fireEvent.keyDown(document.body, { key: '[', metaKey: true });
    expect(path()).toBe('/c/a');
  });

  it('leaves Ctrl+[ to a focused terminal off macOS', () => {
    setPlatform('Linux x86_64');
    fireEvent.click(screen.getByText('b'));
    expect(fireEvent.keyDown(screen.getByLabelText('terminal'), { key: '[', ctrlKey: true })).toBe(true);
    expect(path()).toBe('/c/b');
    fireEvent.keyDown(screen.getByLabelText('composer'), { key: '[', ctrlKey: true });
    expect(path()).toBe('/c/a');
  });
});
