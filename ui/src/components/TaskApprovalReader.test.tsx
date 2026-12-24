import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { TaskApprovalReader } from './TaskApprovalReader';
import type { TaskApprovalReaderProps } from './TaskApprovalReader';

function renderTaskApprovalReader(
  plan = '# Plan\n\nAdd the thing.',
  onApprove = vi.fn(),
  overrides: Partial<TaskApprovalReaderProps> = {}
) {
  return render(
    <TaskApprovalReader
      title="Review task"
      priority="p2"
      plan={plan}
      onApprove={onApprove}
      onReject={vi.fn()}
      onSendFeedback={vi.fn()}
      {...overrides}
    />
  );
}

function toolbarButtons() {
  const toolbar = document.querySelector('.task-approval-actions');
  if (!toolbar) throw new Error('toolbar not found');
  return within(toolbar as HTMLElement).getAllByRole('button');
}

describe('TaskApprovalReader markdown rendering', () => {
  it('keeps the plan visible while disabling every approval mutation capability', () => {
    const onApprove = vi.fn();
    const onReject = vi.fn();
    const onSendFeedback = vi.fn();
    renderTaskApprovalReader('# Plan\n\nVisible context.', onApprove, {
      mutationEnabled: false,
      onReject,
      onSendFeedback,
    });

    expect(screen.getByText('Visible context.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Discard task' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Compact and continue' })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Request changes/ })).toBeDisabled();
    expect(onApprove).not.toHaveBeenCalled();
    expect(onReject).not.toHaveBeenCalled();
    expect(onSendFeedback).not.toHaveBeenCalled();
  });
  it('renders fenced mermaid diagrams through the shared diagram component', async () => {
    const { container } = renderTaskApprovalReader([
      '# Plan',
      '',
      '```mermaid',
      'flowchart TD',
      '  A --> B',
      '```',
    ].join('\n'));

    expect(container.querySelector('[data-testid="mermaid-diagram"]')).not.toBeNull();
    expect(container.querySelector('code.language-mermaid')).not.toBeInTheDocument();
  });

  it('shows exact source highlighting for active mermaid matches', async () => {
    const { container } = renderTaskApprovalReader('```mermaid\nflowchart TD\nA[UniqueNode] --> B\n```');
    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'UniqueNode' } });

    await waitFor(() => expect(container.querySelector('.viewer-find-match--active')?.textContent).toBe('UniqueNode'));
    expect(container.querySelector('.language-mermaid')).toBeInTheDocument();
    expect(container.querySelector('[data-testid="mermaid-diagram"]')).not.toBeInTheDocument();
  });


  it('preserves inline Markdown elements while marking a paragraph match', async () => {
    const { container } = renderTaskApprovalReader('Use `alpha` and [alpha](https://example.test) safely.');
    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'alpha' } });

    await waitFor(() => expect(container.querySelector('.viewer-find-match--active')).toHaveTextContent('alpha'));
    expect(container.querySelector('code')).toHaveTextContent('alpha');
    expect(container.querySelector('a')).toHaveAttribute('href', 'https://example.test');
  });

  it('marks active matches in tight list-item text', async () => {
    const { container } = renderTaskApprovalReader('- alpha\n- beta');
    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'alpha' } });

    await waitFor(() => expect(container.querySelector('li .viewer-find-match--active')).toHaveTextContent('alpha'));
  });
});

describe('TaskApprovalReader feedback action emphasis', () => {
  it('keeps the default approval-oriented toolbar with no notes', () => {
    renderTaskApprovalReader();

    const buttons = toolbarButtons();
    expect(buttons.map((button) => button.getAttribute('aria-label'))).toEqual([
      'Request changes (0)',
      'Continue',
      'Compact and continue',
    ]);
    expect(screen.getByRole('button', { name: 'Discard task' })).toHaveClass('task-approval-header-discard');

    expect(buttons[0]).toBeDisabled();
    expect(buttons[0]).toHaveAttribute(
      'title',
      'Add annotations to the plan before sending feedback'
    );
    expect(buttons[0]).not.toHaveClass('task-approval-btn--recommended');
    expect(buttons[1]).toHaveClass('task-approval-btn--approve');
    expect(buttons[1]).not.toHaveClass('task-approval-btn--subdued');
    expect(buttons[2]).toHaveClass('task-approval-btn--approve');
    expect(buttons[2]).not.toHaveClass('task-approval-btn--subdued');
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('keeps action order stable and recommends sending feedback when notes exist', () => {
    renderTaskApprovalReader('# Plan\n\nAdd the thing.', vi.fn(), {
      contextWindowUsed: 176_000,
      modelContextWindow: 200_000,
    });

    fireEvent.click(screen.getByRole('button', { name: /add note to line 1/i }));
    fireEvent.change(screen.getByPlaceholderText('Add your note...'), {
      target: { value: 'Please adjust this plan.' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Add Note' }));

    const buttons = toolbarButtons();
    expect(buttons.map((button) => button.getAttribute('aria-label'))).toEqual([
      'Request changes (1)',
      'Continue',
      'Compact and continue',
    ]);

    expect(buttons[0]).toBeEnabled();
    expect(buttons[0]).toHaveClass('task-approval-btn--recommended');
    expect(buttons[0]).toHaveAttribute('title', 'Send 1 note as feedback');
    expect(buttons[1]).toHaveClass('task-approval-btn--approve');
    expect(buttons[1]).toHaveClass('task-approval-btn--subdued');
    expect(buttons[2]).toHaveClass('task-approval-btn--approve');
    expect(buttons[2]).toHaveClass('task-approval-btn--subdued');
    expect(buttons[1]).not.toHaveClass('task-approval-btn--recommended-decision');
    expect(buttons[2]).not.toHaveClass('task-approval-btn--recommended-decision');
    expect(screen.getByRole('status')).toHaveTextContent(
      'You have 1 note of unsent feedback'
    );
  });

  it('shows context usage and recommends the lower-pressure start path', () => {
    renderTaskApprovalReader('# Plan', vi.fn(), {
      contextWindowUsed: 96_000,
      modelContextWindow: 200_000,
    });

    expect(screen.getByText('Context')).toBeInTheDocument();
    expect(screen.getByText('48% used')).toBeInTheDocument();
    expect(screen.getByText('Continue recommended')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Continue' }))
      .toHaveClass('task-approval-btn--recommended-decision');
  });

  it('emits both new recommendation modifier classes so the colocated CSS can style them', () => {
    const { rerender, container } = renderTaskApprovalReader('# Plan', vi.fn(), {
      contextWindowUsed: 96_000,
      modelContextWindow: 200_000,
    });

    const continueCue = container.querySelector('.task-approval-context-cue--continue-here');
    expect(continueCue).not.toBeNull();
    expect(continueCue?.querySelector('.task-approval-context-cue__recommendation')).toHaveTextContent('Continue recommended');

    rerender(
      <TaskApprovalReader
        title="Review task"
        priority="p2"
        plan="# Plan"
        contextWindowUsed={176_000}
        modelContextWindow={200_000}
        onApprove={vi.fn()}
        onReject={vi.fn()}
        onSendFeedback={vi.fn()}
      />
    );

    const newConversationCue = container.querySelector('.task-approval-context-cue--compact');
    expect(newConversationCue).not.toBeNull();
    expect(newConversationCue?.querySelector('.task-approval-context-cue__recommendation')).toHaveTextContent('Compact and continue recommended');
  });

  it('recommends compaction when context pressure is high', () => {
    renderTaskApprovalReader('# Plan', vi.fn(), {
      contextWindowUsed: 176_000,
      modelContextWindow: 200_000,
    });

    expect(screen.getByText('88% used')).toBeInTheDocument();
    expect(screen.getByText('Compact and continue recommended')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Compact and continue' }))
      .toHaveClass('task-approval-btn--recommended-decision');
  });

  it('bases the recommendation on a configured compaction threshold', () => {
    renderTaskApprovalReader('# Plan', vi.fn(), {
      contextWindowUsed: 390_000,
      modelContextWindow: 1_000_000,
      continuationThreshold: 400_000,
    });

    expect(screen.getByText('39% used')).toBeInTheDocument();
    expect(screen.getByText('Compact and continue recommended')).toBeInTheDocument();
  });

  it('calls onApprove with the selected handoff', () => {
    const onApprove = vi.fn();
    renderTaskApprovalReader(undefined, onApprove);

    fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
    expect(onApprove).toHaveBeenCalledWith('continue_in_current_conversation');
  });

  it('calls onApprove with the compaction choice', () => {
    const onApprove = vi.fn();
    renderTaskApprovalReader(undefined, onApprove);

    fireEvent.click(screen.getByRole('button', { name: 'Compact and continue' }));
    expect(onApprove).toHaveBeenCalledExactlyOnceWith('compact_and_continue');
  });

  it('clears approving state and shows async approval errors', () => {
    const onApprove = vi.fn();
    const { rerender } = renderTaskApprovalReader(undefined, onApprove);

    fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
    expect(screen.getByText('Approving...')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Compact and continue' })).toBeDisabled();

    rerender(
      <TaskApprovalReader
        title="Review task"
        priority="p2"
        plan="# Plan\n\nAdd the thing."
        approvalError="Target branch already exists"
        onApprove={onApprove}
        onReject={vi.fn()}
        onSendFeedback={vi.fn()}
      />
    );

    expect(screen.getByRole('alert')).toHaveTextContent('Target branch already exists');
    expect(screen.queryByText('Approving...')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Continue' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Compact and continue' })).toBeEnabled();
  });
});


describe('TaskApprovalReader shared find integration', () => {
  it('opens shared find and restores focus to the opener on Escape', async () => {
    renderTaskApprovalReader('# Plan\n\nalpha\nbeta alpha');

    const findButton = screen.getByRole('button', { name: 'Find in task approval' });
    findButton.focus();
    fireEvent.click(findButton);

    const input = screen.getByRole('textbox', { name: 'Find in viewer' });
    fireEvent.change(input, { target: { value: 'alpha' } });

    await waitFor(() => expect(input).toHaveValue('alpha'));

    fireEvent.keyDown(input, { key: 'Escape' });

    await waitFor(() => expect(screen.queryByRole('textbox', { name: 'Find in viewer' })).toBeNull());
    expect(findButton).toHaveFocus();
  });

  it('preserves original task text when overlapping find fragments are highlighted', async () => {
    renderTaskApprovalReader('# Plan\n\nbanana');

    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'ana' } });

    await waitFor(() => expect(document.querySelector('[data-line="3"]')?.textContent).toContain('banana'));
    await waitFor(() => expect(document.querySelectorAll('mark').length).toBe(1));
  });

  it('lets find Escape close the find bar without dismissing the approval reader or note dialog precedence', () => {
    renderTaskApprovalReader('# Plan\n\nalpha');

    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    expect(screen.getByRole('textbox', { name: 'Find in viewer' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /add note to line 1/i }));
    expect(screen.getByPlaceholderText('Add your note...')).toBeInTheDocument();

    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.getByRole('textbox', { name: 'Find in viewer' })).toBeInTheDocument();
    expect(screen.queryByPlaceholderText('Add your note...')).not.toBeInTheDocument();
    expect(screen.getByText('Review task')).toBeInTheDocument();

    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('textbox', { name: 'Find in viewer' })).not.toBeInTheDocument();
    expect(screen.getByText('Review task')).toBeInTheDocument();
  });

  it('ignores a compatibility click on the annotation backdrop until a new tap starts there', () => {
    const { container } = renderTaskApprovalReader();
    fireEvent.click(screen.getByRole('button', { name: /add note to line 1/i }));
    const backdrop = container.querySelector('.task-approval-annotation-overlay');
    if (!backdrop) throw new Error('annotation backdrop not found');

    fireEvent.mouseDown(backdrop);
    fireEvent.mouseUp(backdrop);
    fireEvent.click(backdrop);
    expect(screen.getByPlaceholderText('Add your note...')).toBeInTheDocument();

    fireEvent.pointerDown(backdrop, { pointerType: 'touch' });
    fireEvent.click(backdrop);
    expect(screen.queryByPlaceholderText('Add your note...')).not.toBeInTheDocument();
  });

  it('leaves repeated Ctrl/Cmd+F routed to the existing task find input', async () => {
    renderTaskApprovalReader('# Plan\n\nalpha\nbeta alpha');

    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    const input = screen.getByRole('textbox', { name: 'Find in viewer' });
    fireEvent.change(input, { target: { value: 'alpha' } });

    expect(input).toHaveFocus();
    fireEvent.keyDown(window, { key: 'f', ctrlKey: true, bubbles: true, cancelable: true });
    await waitFor(() => expect(input).toHaveFocus());
    expect((input as HTMLInputElement).selectionStart).toBe((input as HTMLInputElement).selectionEnd);
  });

  it('does not open find behind task-approval dialogs', () => {
    renderTaskApprovalReader('# Plan\n\nalpha');

    fireEvent.click(screen.getByRole('button', { name: /add note to line 1/i }));
    const cancel = screen.getByRole('button', { name: 'Cancel' });
    fireEvent.keyDown(cancel, { key: 'f', ctrlKey: true, bubbles: true, cancelable: true });
    expect(screen.queryByRole('textbox', { name: 'Find in viewer' })).toBeNull();
  });

  it('clears task-plan marks when find closes', async () => {
    renderTaskApprovalReader('# Plan\n\nbanana');

    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'ana' } });
    await waitFor(() => expect(document.querySelectorAll('mark').length).toBe(1));

    fireEvent.click(screen.getByRole('button', { name: 'Close' }));

    await waitFor(() => expect(screen.queryByRole('textbox', { name: 'Find in viewer' })).toBeNull());
    expect(document.querySelector('mark')).toBeNull();
  });

  it('resets task find state when the plan content changes under the same mounted reader', async () => {
    const { rerender } = renderTaskApprovalReader('# Plan\n\nalpha');

    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'alpha' } });
    await waitFor(() => expect(screen.getByText('1 of 1')).toBeInTheDocument());

    rerender(
      <TaskApprovalReader
        title="Task"
        priority="high"
        plan="# Plan\n\nbeta"
        onApprove={vi.fn()}
        onReject={vi.fn()}
        onSendFeedback={vi.fn()}
      />,
    );

    await waitFor(() => expect(screen.queryByRole('textbox', { name: 'Find in viewer' })).toBeNull());
    expect(screen.queryByText('1 of 1')).not.toBeInTheDocument();
  });

  it('renders inline-code and fenced-code text visibly in the task plan surface', () => {
    renderTaskApprovalReader([
      '# Plan',
      '',
      'Use `alpha` inline and [alpha link](https://example.com).',
      '',
      '```ts',
      'const alpha = true;',
      '```',
    ].join('\n'));

    expect(screen.getByText('alpha link')).toBeInTheDocument();
    expect(screen.getByText('const')).toBeInTheDocument();
    expect(screen.getByText('true')).toBeInTheDocument();
  });

  it('drives task find counts and active navigation from projected markdown blocks', async () => {
    const originalScrollIntoView = HTMLElement.prototype.scrollIntoView;
    const scrollIntoView = vi.fn();
    HTMLElement.prototype.scrollIntoView = scrollIntoView;
    try {
    renderTaskApprovalReader([
      '# Plan',
      '',
      'Use **alpha** in prose.',
      '',
      '```ts',
      'const alpha = true;',
      '```',
    ].join('\n'));

    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'alpha' } });

    await waitFor(() => expect(screen.getByText('1 of 2')).toBeInTheDocument());
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(screen.getByText('2 of 2')).toBeInTheDocument();
    await waitFor(() => expect(scrollIntoView).toHaveBeenCalled());
    } finally {
      HTMLElement.prototype.scrollIntoView = originalScrollIntoView;
    }
  });

  it('preserves nested list and blockquote children while find is active', async () => {
    renderTaskApprovalReader([
      '- first alpha paragraph',
      '',
      '  nested paragraph',
      '  - nested item',
      '',
      '> quoted alpha paragraph',
      '>',
      '> second quoted paragraph',
    ].join('\n'));

    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'alpha' } });

    await waitFor(() => expect(screen.getByText('1 of 2')).toBeInTheDocument());
    expect(screen.getByText('nested paragraph')).toBeInTheDocument();
    expect(screen.getByText('nested item')).toBeInTheDocument();
    expect(screen.getByText('second quoted paragraph')).toBeInTheDocument();
  });

  it('marks the exact active occurrence inside fenced code', async () => {
    renderTaskApprovalReader('```ts\nconst fencedToken = true;\n```');
    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'fencedToken' } });

    await waitFor(() => expect(screen.getByText('1 of 1')).toBeInTheDocument());
    await waitFor(() => expect(document.querySelector('.viewer-find-match--active')?.textContent).toBe('fencedToken'));
  });

  it('keeps same-line table-cell matches attached to their own display block', async () => {
    renderTaskApprovalReader('| first | secondToken |\n| --- | --- |\n| alpha | beta |');
    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'secondToken' } });

    await waitFor(() => expect(screen.getByText('1 of 1')).toBeInTheDocument());
    await waitFor(() => {
      const activeMark = document.querySelector('.viewer-find-match--active');
      expect(activeMark?.textContent).toBe('secondToken');
      expect(activeMark?.closest('th')?.textContent).toBe('secondToken');
    });
  });

  it('marks indexed level-four headings and bare fenced code', async () => {
    renderTaskApprovalReader('#### Deep heading token\n\n```\nbareFenceToken\n```');
    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    const input = screen.getByRole('textbox', { name: 'Find in viewer' });

    fireEvent.change(input, { target: { value: 'heading token' } });
    await waitFor(() => expect(document.querySelector('.viewer-find-match--active')?.closest('h4')).not.toBeNull());

    fireEvent.change(input, { target: { value: 'bareFenceToken' } });
    await waitFor(() => expect(document.querySelector('.viewer-find-match--active')?.closest('pre')).not.toBeNull());
  });

  it('preserves exact spacing offsets between projected task text and rendered highlights', async () => {
    renderTaskApprovalReader('# Plan\n\nfoo  bar');

    fireEvent.click(screen.getByRole('button', { name: 'Find in task approval' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: '  b' } });

    await waitFor(() => expect(screen.getByText('1 of 1')).toBeInTheDocument());
    const mark = document.querySelector('mark');
    expect(mark).not.toBeNull();
    expect(mark?.textContent).toBe('  b');
    expect(screen.getByText((_, element) => element?.textContent === 'foo  bar')).toBeInTheDocument();
  });

  it('renders only one notes badge when notes exist', () => {
    renderTaskApprovalReader('# Plan\n\nAdd the thing.');

    fireEvent.click(screen.getByRole('button', { name: /add note to line 1/i }));
    fireEvent.change(screen.getByPlaceholderText('Add your note...'), {
      target: { value: 'Please adjust this plan.' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Add Note' }));

    expect(screen.getAllByRole('button', { name: '1 notes' })).toHaveLength(1);
  });
});

it('keeps task plans on standard Markdown rather than conversation disclosures', () => {
  const { container } = renderTaskApprovalReader('<details><summary>Summary</summary>\n\nBody **target**\n\n</details>');
  expect(container.querySelector('details, summary')).toBeNull();
  expect(screen.getByText('target')).toBeInTheDocument();
});
