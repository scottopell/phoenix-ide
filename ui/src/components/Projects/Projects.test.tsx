import { fireEvent, render, screen, within } from '@testing-library/react';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { ProjectBlueprintEditor } from './ProjectBlueprintEditor';
import { ProjectCreationFields } from './ProjectCreationFields';
import { getProjectCreationIntent, type ProjectCreationOption, type ProjectCreationSelection } from './projectCreationIntent';
import { ArchivedProjectHeader, ProjectGroups } from './ProjectGroups';

const first = { id: 'first', name: 'Reading', archived: false, members: [{ id: 'a', content: 'Member A' }] };
const second = { id: 'second', name: 'Reading', archived: false, members: [{ id: 'b', content: 'Member B' }] };
const retired = { id: 'retired', name: 'Archive example', archived: true, members: [{ id: 'c', content: 'Member C' }] };
const projects = [first, second, retired];

function button(name: string) {
  return screen.getByRole('button', { name });
}

describe('Project groups', () => {
  it('archives by stable ID, without changing member content before an authoritative refresh', () => {
    const onArchive = vi.fn();
    const { rerender } = render(<ProjectGroups projects={projects} onArchive={onArchive} />);
    expect(screen.getAllByRole('region', { name: 'Reading' })).toHaveLength(2);
    expect(screen.queryByText('Archive example')).not.toBeInTheDocument();

    const group = screen.getAllByRole('region', { name: 'Reading' }).find(row => within(row).queryByText('Member B'))!;
    fireEvent.click(within(group).getByRole('button', { name: 'Archive Project' }));
    fireEvent.click(button('Cancel'));
    expect(onArchive).not.toHaveBeenCalled();
    fireEvent.click(within(group).getByRole('button', { name: 'Archive Project' }));
    expect(screen.getByText(/Existing conversations stay as they are/)).toBeVisible();
    fireEvent.click(within(screen.getByTitle('Archive Reading?')).getByRole('button', { name: 'Archive Project' }));
    expect(onArchive).toHaveBeenCalledExactlyOnceWith('second');
    expect(screen.getByText('Member B')).toBeVisible();

    rerender(<ProjectGroups projects={projects} onArchive={onArchive} archiveFeedback={{ projectId: 'second', kind: 'pending' }} />);
    expect(within(screen.getByTitle('Archive Reading?')).getByRole('button', { name: 'Archive Project' })).toBeDisabled();
    rerender(<ProjectGroups projects={projects} onArchive={onArchive} archiveFeedback={{ projectId: 'second', kind: 'error', message: 'Archive refused' }} />);
    expect(screen.getByRole('alert')).toHaveTextContent('Archive refused');
    fireEvent.click(button('Cancel'));
    const firstGroup = screen.getAllByRole('region', { name: 'Reading' }).find(row => within(row).queryByText('Member A'))!;
    fireEvent.click(within(firstGroup).getByRole('button', { name: 'Archive Project' }));
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    fireEvent.click(button('Cancel'));
    rerender(<ProjectGroups projects={[{ ...second, archived: true }, { ...first, name: 'Renamed' }, retired]} onArchive={onArchive} />);
    expect(screen.getByRole('region', { name: 'Renamed' })).toContainElement(screen.getByText('Member A'));
    expect(screen.queryByText('Member B')).not.toBeInTheDocument();
  });

  it('shows the archived header only while viewing an open member, without controlling History content', () => {
    const { rerender } = render(<ArchivedProjectHeader context={{ kind: 'open_member', project: retired }} />);
    expect(screen.getByText('(archived Project)')).toBeVisible();
    rerender(<ArchivedProjectHeader context={{ kind: 'open_member', project: first }} />);
    expect(screen.queryByText('(archived Project)')).not.toBeInTheDocument();
    rerender(<><ArchivedProjectHeader context={{ kind: 'other' }} /><a href="#history-member">Member C</a></>);
    expect(screen.queryByText('(archived Project)')).not.toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Member C' })).toBeVisible();
  });
});

describe('Project blueprint editor', () => {
  it('keeps stable rows while editing duplicate text and submits original paths in edited order', () => {
    const onSave = vi.fn();
    render(<ProjectBlueprintEditor projectId="first" initialRoots={['/shared', '/shared']} onSave={onSave} />);
    const originalSecond = screen.getByRole('textbox', { name: 'Root 2 path' });
    expect(button('Move root 1 up')).toBeDisabled();
    fireEvent.click(button('Move root 2 up'));
    expect(screen.getByRole('textbox', { name: 'Root 1 path' })).toBe(originalSecond);
    fireEvent.change(originalSecond, { target: { value: '/another checkout ' } });
    fireEvent.click(button('Add root'));
    expect(button('Save blueprint')).toBeDisabled();
    fireEvent.change(screen.getByRole('textbox', { name: 'Root 3 path' }), { target: { value: '/docs' } });
    fireEvent.click(button('Remove root 2'));
    fireEvent.click(button('Save blueprint'));
    expect(onSave).toHaveBeenCalledExactlyOnceWith('first', ['/another checkout ', '/docs']);
  });

  it('blocks empty, blank, and pending saves and keeps a rejected draft for correction', () => {
    const onSave = vi.fn();
    const { rerender } = render(<ProjectBlueprintEditor projectId="first" initialRoots={['/docs']} onSave={onSave} />);
    fireEvent.click(button('Remove root 1'));
    expect(button('Save blueprint')).toBeDisabled();
    fireEvent.click(button('Add root'));
    const input = () => screen.getByRole('textbox', { name: 'Root 1 path' });
    fireEvent.change(input(), { target: { value: '  ' } });
    expect(button('Save blueprint')).toBeDisabled();
    fireEvent.change(input(), { target: { value: '/changed' } });
    rerender(<ProjectBlueprintEditor projectId="first" initialRoots={['/docs']} onSave={onSave} pending />);
    expect(button('Save blueprint')).toBeDisabled();
    expect(input()).toBeDisabled();
    rerender(<ProjectBlueprintEditor projectId="first" initialRoots={['/docs']} onSave={onSave} error="Both configured roots resolve to /docs" />);
    expect(screen.getByRole('alert')).toHaveTextContent('Both configured roots resolve to /docs');
    expect(input()).toHaveValue('/changed');
    expect(onSave).not.toHaveBeenCalled();
    rerender(<ProjectBlueprintEditor projectId="second" initialRoots={['/new']} onSave={onSave} />);
    expect(input()).toHaveValue('/new');
  });
});

const options: readonly ProjectCreationOption[] = [
  { ...first, rootKind: 'has_git' },
  { ...second, rootKind: 'all_non_git' },
  { ...retired, rootKind: 'has_git' },
  { id: 'unknown', name: 'Unclassified', archived: false, rootKind: 'unknown' },
];

function CreationHarness({ projects = options }: { projects?: readonly ProjectCreationOption[] }) {
  const [selection, onChange] = useState<ProjectCreationSelection | null>(null);
  const intent = getProjectCreationIntent(projects, selection);
  return (
    <>
      <ProjectCreationFields projects={projects} selection={selection} onChange={onChange} />
      <output aria-label="Creation intent">{JSON.stringify(intent)}</output>
    </>
  );
}

describe('Project creation fields', () => {
  it('offers one request-wide policy for Git-containing blueprints, omits it for all-direct and unknown', () => {
    render(<CreationHarness />);
    const selector = screen.getByRole('combobox', { name: 'Project' });
    const intent = screen.getByLabelText('Creation intent');
    expect(screen.getAllByRole('option', { name: 'Reading' })).toHaveLength(2);
    expect(screen.queryByRole('option', { name: 'Archive example' })).not.toBeInTheDocument();
    fireEvent.change(selector, { target: { value: 'first' } });
    expect(screen.getAllByRole('group', { name: 'Workspace' })).toHaveLength(1);
    expect(screen.getAllByRole('radio')).toHaveLength(2);
    expect(screen.getByRole('radio', { name: /Create a managed worktree/ })).toBeChecked();
    expect(screen.getByRole('note')).toHaveTextContent(/does not coordinate simultaneous writes/);
    expect(screen.getByText(/applies to every Git root/)).toBeVisible();
    fireEvent.click(screen.getByRole('radio', { name: /Use this checkout/ }));
    expect(intent).toHaveTextContent('{"projectId":"first","workspace":"use_this_checkout"}');
    fireEvent.change(selector, { target: { value: 'second' } });
    expect(screen.queryByRole('group', { name: 'Workspace' })).not.toBeInTheDocument();
    expect(intent).toHaveTextContent('{"projectId":"second"}');
    fireEvent.change(selector, { target: { value: 'unknown' } });
    expect(screen.queryByRole('radio')).not.toBeInTheDocument();
    expect(screen.getByText(/until the Project roots are classified/)).toBeVisible();
    expect(intent).toHaveTextContent('null');
    fireEvent.change(selector, { target: { value: 'first' } });
    expect(intent).toHaveTextContent('{"projectId":"first","workspace":"managed_worktree"}');
  });

  it('invalidates a selection after archive, both in the UI and at submit', () => {
    const { rerender } = render(<CreationHarness />);
    const selector = screen.getByRole('combobox', { name: 'Project' });
    fireEvent.change(selector, { target: { value: 'first' } });
    rerender(<CreationHarness projects={options.map(option => option.id === 'first' ? { ...option, archived: true } : option)} />);
    expect(selector).toHaveValue('');
    expect(screen.queryByRole('radio')).not.toBeInTheDocument();
    expect(screen.getByText(/selected Project is no longer available/)).toBeVisible();
    expect(screen.getByLabelText('Creation intent')).toHaveTextContent('null');
  });

  it('does not submit a stale workspace choice after the blueprint is reclassified as all non-Git', () => {
    expect(getProjectCreationIntent(options, { projectId: 'second', workspace: 'use_this_checkout' }))
      .toEqual({ projectId: 'second' });
  });

  it('shows server rejection and disables every input while the caller is pending', () => {
    render(<ProjectCreationFields projects={options} selection={{ projectId: 'first' }} onChange={vi.fn()} disabled error="Project was archived before acceptance" />);
    expect(screen.getByRole('combobox')).toBeDisabled();
    expect(screen.getByRole('radio', { name: /Use this checkout/ })).toBeDisabled();
    expect(screen.getByRole('alert')).toHaveTextContent('Project was archived before acceptance');
  });
});
