import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { useState } from 'react';
import { afterEach, describe, expect, it } from 'vitest';
import { usePanePress } from './usePanePress';

function Harness() {
  const [pane, setPane] = useState<HTMLElement | null>(null);
  usePanePress(pane);
  return (
    <>
      <div ref={setPane} data-testid="pane">
        <nav className="conversation-rail"><button type="button">row</button></nav>
        <div id="messages"><p>text</p><button type="button" className="annotation-margin-item"><span>item</span></button></div>
        <button type="button">other</button>
      </div>
      <div className="conversation-rail-card">card</div>
      <div className="annotation-popover"><button type="button">popover row</button></div>
      <p>outside</p>
    </>
  );
}
const press = (text: string, init: object = {}) => fireEvent.pointerDown(screen.getByText(text), { pointerType: 'mouse', button: 0, buttons: 1, ...init });
const state = () => screen.getByTestId('pane').dataset['press'];

afterEach(cleanup);

describe('usePanePress', () => {
  it.each([['text', 'transcript'], ['row', 'rail'], ['card', 'rail'], ['item', 'margin'], ['popover row', 'margin'], ['other', undefined], ['outside', undefined]])('a press on %s is %s', (text, expected) => {
    render(<Harness />);
    press(text);
    expect(state()).toBe(expected);
  });

  it.each([{ pointerType: 'touch' }, { button: 2 }])('ignores %j', (init) => {
    render(<Harness />);
    press('text', init);
    expect(state()).toBeUndefined();
  });

  it.each(['pointerup', 'pointercancel', 'dragstart', 'dragend', 'blur'])('ends on %s at the window', (type) => {
    render(<Harness />);
    press('text');
    fireEvent(window, new Event(type));
    expect(state()).toBeUndefined();
  });

  it('survives focus moving between elements during the press', () => {
    render(<Harness />);
    press('text');
    fireEvent.blur(screen.getByText('row'));
    expect(state()).toBe('transcript');
  });

  it('ends on the first move with no button held, so a lost release cannot leave the rail inert', () => {
    render(<Harness />);
    press('text');
    fireEvent.pointerMove(screen.getByText('text'), { buttons: 1 });
    expect(state()).toBe('transcript');
    fireEvent.pointerMove(screen.getByText('row'), { buttons: 0 });
    expect(state()).toBeUndefined();
  });

  it('ends a margin press whose release was lost', () => {
    render(<Harness />);
    press('item');
    fireEvent.pointerMove(screen.getByText('text'), { buttons: 1 });
    expect(state()).toBe('margin');
    fireEvent.pointerMove(screen.getByText('text'), { buttons: 0 });
    expect(state()).toBeUndefined();
  });

  it('is replaced by a later press and dropped on unmount', () => {
    const { unmount } = render(<Harness />);
    press('text');
    press('outside');
    expect(state()).toBeUndefined();
    press('row');
    const pane = screen.getByTestId('pane');
    unmount();
    expect(pane.dataset['press']).toBeUndefined();
  });
});
