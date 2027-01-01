import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { ManagedProjectRecoveryReview, ManagedProjects } from './ManagedProjects';

const roots: [string, string][] = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

describe('managed Project recovery review', () => {
  it('shows the original and changed recipe without replacing the request', async () => {
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: async () => [{ id: 'p', name: 'Project', checkout_one: '/first', checkout_two: '/changed', shared_folder: '/shared' }] });
    vi.stubGlobal('fetch', fetchMock);
    render(<ManagedProjectRecoveryReview projectId="p" expectedRoots={roots} />);
    fireEvent.click(screen.getByRole('button', { name: 'Review saved and current Project' }));
    expect(await screen.findByText('Git checkout 2: saved /second; current /changed')).toBeInTheDocument();
    expect(screen.getByText(/original request remains|different Project cannot replace/i)).toBeInTheDocument();
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith('/api/managed-projects');
  });

  it.each([
    { saved: [['git_checkout', '/first']] as [string, string][], second: '/second', shared: '/shared', checkoutText: 'Git checkout 2: saved (absent); current /second', sharedText: 'Shared folder: saved (absent); current /shared' },
    { saved: roots, second: null, shared: null, checkoutText: 'Git checkout 2: saved /second; current (absent)', sharedText: 'Shared folder: saved /shared; current (absent)' },
  ])('shows added and removed roles explicitly', async ({ saved, second, shared, checkoutText, sharedText }) => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => [{ id: 'p', name: 'Project', checkout_one: '/first', checkout_two: second, shared_folder: shared }] }));
    render(<ManagedProjectRecoveryReview projectId="p" expectedRoots={saved} />);
    fireEvent.click(screen.getByRole('button', { name: 'Review saved and current Project' }));
    expect(await screen.findByText(checkoutText)).toBeInTheDocument();
    expect(screen.getByText(sharedText)).toBeInTheDocument();
  });

  it('reports an archived or otherwise unavailable Project without inventing a current recipe', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => [] }));
    render(<ManagedProjectRecoveryReview projectId="p" expectedRoots={roots} />);
    fireEvent.click(screen.getByRole('button', { name: 'Review saved and current Project' }));
    expect(await screen.findByText(/archived, unavailable, or unsupported/)).toBeInTheDocument();
    expect(screen.getByText('Git checkout 2: saved /second')).toBeInTheDocument();
    expect(screen.queryByText(/current \/changed/)).not.toBeInTheDocument();
  });
});


describe('managed Project lifecycle', () => {
  it('retains a stale edit and reviews current data without silently replacing it', async () => {
    const original = { id: 'p', name: 'Original', checkout_one: '/first', checkout_two: null, shared_folder: null };
    const changed = { ...original, name: 'Changed elsewhere' };
    const fetchMock = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: async () => [original] })
      .mockResolvedValueOnce({ ok: false, status: 409 })
      .mockResolvedValueOnce({ ok: true, json: async () => [changed] });
    vi.stubGlobal('fetch', fetchMock);
    render(<ManagedProjects onSelect={() => {}} onInvalidate={() => {}} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'p' } });
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    const editForm = screen.getByRole('button', { name: 'Save changes' }).closest('form')!;
    const name = within(editForm).getByRole('textbox', { name: 'Name' });
    fireEvent.change(name, { target: { value: 'My unsaved draft' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Your draft was not saved');
    fireEvent.click(screen.getByRole('button', { name: 'Review current Project' }));
    expect(await screen.findByText(/Current: Changed elsewhere/)).toBeInTheDocument();
    expect(screen.getByDisplayValue('My unsaved draft')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Use reviewed version as save baseline' }));
    expect(screen.getByDisplayValue('My unsaved draft')).toBeInTheDocument();
    fetchMock.mockResolvedValueOnce({ ok: false, status: 409 });
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(4));
    const calls = fetchMock.mock.calls as unknown as [string, { body: string }][];
    const request = JSON.parse(calls[3]![1].body);
    expect(request.expected.name).toBe('Changed elsewhere');
    expect(request.replacement.name).toBe('My unsaved draft');
    expect(await screen.findByRole('alert')).toHaveTextContent('Your draft was not saved');
    expect(screen.getByDisplayValue('My unsaved draft')).toBeInTheDocument();
  });

  it.each(['changed', 'archived'])('invalidates launch after reviewing a %s recipe without losing the edit', async (kind) => {
    const original = { id: 'p', name: 'Same', checkout_one: '/first', checkout_two: null, shared_folder: null };
    const current = { ...original, checkout_one: '/different' };
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [original] })
      .mockResolvedValueOnce({ ok: true, json: async () => kind === 'changed' ? [current] : [] }));
    const onSelect = vi.fn(); const onInvalidate = vi.fn();
    render(<ManagedProjects onSelect={onSelect} onInvalidate={onInvalidate} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'p' } });
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    const form = screen.getByRole('button', { name: 'Save changes' }).closest('form')!;
    fireEvent.change(within(form).getByRole('textbox', { name: 'Name' }), { target: { value: 'Draft' } });
    fireEvent.click(screen.getByRole('button', { name: 'Review current Project' }));
    await waitFor(() => expect(onInvalidate).toHaveBeenCalledTimes(1));
    expect(screen.getByDisplayValue('Draft')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel edit' }));
    expect(screen.getByRole('combobox')).toHaveValue('');
    expect(screen.getByRole('status')).toHaveTextContent('Select a current Project');
    expect(onSelect).toHaveBeenCalledTimes(1);
    if (kind === 'changed') {
      fireEvent.change(screen.getByRole('combobox'), { target: { value: 'p' } });
      expect(onSelect).toHaveBeenLastCalledWith(current);
    } else {
      fireEvent.click(screen.getByRole('button', { name: 'Use ordinary creation' }));
      expect(onSelect).toHaveBeenLastCalledWith(null);
      expect(screen.queryByRole('status')).not.toBeInTheDocument();
    }
  });

  it.each(['edit', 'archive'])('does not reselect a conflicted %s snapshot until the list is refreshed', async (operation) => {
    const a = { id: 'a', name: 'A', checkout_one: '/a', checkout_two: null, shared_folder: null };
    const updated = { ...a, checkout_one: '/new' };
    const b = { ...a, id: 'b', name: 'B', checkout_one: '/b' };
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [a, b] })
      .mockResolvedValueOnce({ ok: false, status: 409 })
      .mockResolvedValueOnce({ ok: true, json: async () => [updated, b] }));
    const onSelect = vi.fn();
    render(<ManagedProjects onSelect={onSelect} onInvalidate={() => {}} />);
    const selector = await screen.findByRole('combobox');
    fireEvent.change(selector, { target: { value: 'a' } });
    if (operation === 'edit') {
      fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
      fireEvent.change(within(screen.getByRole('button', { name: 'Save changes' }).closest('form')!).getByRole('textbox', { name: 'Name' }), { target: { value: 'Draft' } });
      fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    } else {
      fireEvent.click(screen.getByRole('button', { name: 'Archive Project' }));
      fireEvent.click(screen.getByRole('button', { name: 'Confirm archive' }));
    }
    await screen.findByRole('alert');
    if (operation === 'edit') expect(screen.getByDisplayValue('Draft')).toBeInTheDocument();
    expect(within(selector).getByRole('option', { name: 'A' })).toBeDisabled();
    fireEvent.change(selector, { target: { value: 'a' } });
    expect(onSelect).toHaveBeenCalledTimes(1);
    fireEvent.change(selector, { target: { value: 'b' } });
    expect(onSelect).toHaveBeenLastCalledWith(b);
    fireEvent.change(selector, { target: { value: 'a' } });
    expect(onSelect).toHaveBeenLastCalledWith(b);
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    fireEvent.click(screen.getByRole('button', { name: 'Review current Project' }));
    await screen.findByText(/Current: B/);
    fireEvent.change(selector, { target: { value: 'a' } });
    expect(onSelect).toHaveBeenLastCalledWith(updated);
  });

  it('locks edit inputs during PUT and announces successful updates even after unmount', async () => {
    const project = { id: 'p', name: 'P', checkout_one: '/p', checkout_two: null, shared_folder: null };
    let resolveSave!: (value: unknown) => void;
    const pending = new Promise(resolve => { resolveSave = resolve; });
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [project] }).mockReturnValueOnce(pending));
    const changed = vi.fn(); window.addEventListener('managed-projects-changed', changed);
    const view = render(<ManagedProjects onSelect={() => {}} onInvalidate={() => {}} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'p' } });
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    const form = screen.getByRole('button', { name: 'Save changes' }).closest('form')!;
    fireEvent.submit(form);
    expect(within(form).getByRole('textbox', { name: 'Name' })).toBeDisabled();
    view.unmount();
    await act(async () => { resolveSave({ ok: true, json: async () => project }); await pending; });
    expect(changed).toHaveBeenCalledTimes(1);
    window.removeEventListener('managed-projects-changed', changed);
  });

  it('announces successful archive after the editor unmounts', async () => {
    const project = { id: 'p', name: 'P', checkout_one: '/p', checkout_two: null, shared_folder: null };
    let resolveArchive!: (value: unknown) => void;
    const pending = new Promise(resolve => { resolveArchive = resolve; });
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [project] }).mockReturnValueOnce(pending));
    const changed = vi.fn(); window.addEventListener('managed-projects-changed', changed);
    const view = render(<ManagedProjects onSelect={() => {}} onInvalidate={() => {}} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'p' } });
    fireEvent.click(screen.getByRole('button', { name: 'Archive Project' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm archive' }));
    view.unmount();
    await act(async () => { resolveArchive({ ok: true }); await pending; });
    expect(changed).toHaveBeenCalledTimes(1);
    window.removeEventListener('managed-projects-changed', changed);
  });

  it('dismisses an old archive confirmation when an edit is saved', async () => {
    const project = { id: 'p', name: 'P', checkout_one: '/p', checkout_two: null, shared_folder: null };
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [project] })
      .mockResolvedValueOnce({ ok: true, json: async () => ({ ...project, name: 'New' }) }));
    render(<ManagedProjects onSelect={() => {}} onInvalidate={() => {}} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'p' } });
    fireEvent.click(screen.getByRole('button', { name: 'Archive Project' }));
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Confirm archive' })).not.toBeInTheDocument());
  });

  it('binds archive to the reviewed recipe and invalidates on conflict', async () => {
    const project = { id: 'p', name: 'Same', checkout_one: '/first', checkout_two: null, shared_folder: null };
    const fetchMock = vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [project] }).mockResolvedValueOnce({ ok: false, status: 409 });
    vi.stubGlobal('fetch', fetchMock); const invalidated = vi.fn();
    render(<ManagedProjects onSelect={() => {}} onInvalidate={invalidated} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'p' } });
    fireEvent.click(screen.getByRole('button', { name: 'Archive Project' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm archive' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Project changed');
    expect(invalidated).toHaveBeenCalledTimes(1);
    const calls = fetchMock.mock.calls as unknown as [string, { body: string }][];
    const call = calls[1]!;
    expect(JSON.parse(call[1].body)).toEqual({ name: 'Same', checkout_one: '/first', checkout_two: null, shared_folder: null });
    expect(screen.queryByRole('button', { name: 'Confirm archive' })).not.toBeInTheDocument();
  });

  it('clears the old editor and archive confirmation when a new Project is saved', async () => {
    const a = { id: 'a', name: 'A', checkout_one: '/a', checkout_two: null, shared_folder: null };
    const b = { ...a, id: 'b', name: 'B', checkout_one: '/b' };
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [a] }).mockResolvedValueOnce({ ok: true, json: async () => b }));
    const onSelect = vi.fn();
    render(<ManagedProjects onSelect={onSelect} onInvalidate={() => {}} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'a' } });
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    fireEvent.click(screen.getByRole('button', { name: 'Archive Project' }));
    fireEvent.click(screen.getByText('Save a Project'));
    const create = screen.getByRole('button', { name: 'Save Project' }).closest('form')!;
    const inputs = create.querySelectorAll('input');
    fireEvent.change(inputs[0]!, { target: { value: 'B' } });
    fireEvent.change(inputs[1]!, { target: { value: '/b' } });
    fireEvent.submit(create);
    await waitFor(() => expect(onSelect).toHaveBeenLastCalledWith(b));
    expect(screen.queryByRole('button', { name: 'Save changes' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Confirm archive' })).not.toBeInTheDocument();
    expect(screen.getByRole('combobox')).toHaveValue('b');
  });

  it('does not retarget the parent after the editor unmounts during a save', async () => {
    const project = { id: 'a', name: 'A', checkout_one: '/a', checkout_two: null, shared_folder: null };
    let resolveSave!: (value: unknown) => void;
    const pending = new Promise(resolve => { resolveSave = resolve; });
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [project] }).mockReturnValueOnce(pending));
    const onSelect = vi.fn();
    const view = render(<ManagedProjects onSelect={onSelect} onInvalidate={() => {}} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'a' } });
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    view.unmount();
    await act(async () => { resolveSave({ ok: true, json: async () => project }); await pending; });
    expect(onSelect).toHaveBeenCalledTimes(1);
  });

  it('keeps selection bound while a save is pending and rejects duplicate submissions', async () => {
    const a = { id: 'a', name: 'A', checkout_one: '/a', checkout_two: null, shared_folder: null };
    const b = { ...a, id: 'b', name: 'B', checkout_one: '/b' };
    let resolveSave!: (value: unknown) => void;
    const pending = new Promise(resolve => { resolveSave = resolve; });
    const fetchMock = vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [a, b] }).mockReturnValueOnce(pending);
    const onSelect = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    render(<ManagedProjects onSelect={onSelect} onInvalidate={() => {}} />);
    const selector = await screen.findByRole('combobox');
    fireEvent.change(selector, { target: { value: 'a' } });
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    const form = screen.getByRole('button', { name: 'Save changes' }).closest('form')!;
    fireEvent.submit(form);
    fireEvent.submit(form);
    expect(selector).toBeDisabled();
    fireEvent.change(selector, { target: { value: 'b' } });
    expect(onSelect).toHaveBeenLastCalledWith(a);
    expect(fetchMock).toHaveBeenCalledTimes(2);
    await act(async () => { resolveSave({ ok: true, json: async () => a }); await pending; });
    fireEvent.change(selector, { target: { value: 'b' } });
    expect(onSelect).toHaveBeenLastCalledWith(b);
  });
});

const collidingRoots = [
  { shape: 'two checkouts', checkoutTwo: '/other/build/', shared: '/data/shared', labels: 'Git checkout 1 and Git checkout 2' },
  { shape: 'checkout and shared folder', checkoutTwo: '/other/service', shared: '/data/build', labels: 'Git checkout 1 and Shared folder' },
];

function fillRecipe(form: HTMLElement, recipe: { name: string; checkoutOne: string; checkoutTwo: string; shared: string }) {
  const fields = within(form);
  fireEvent.change(fields.getByLabelText('Name'), { target: { value: recipe.name } });
  fireEvent.change(fields.getByLabelText('Git checkout 1'), { target: { value: recipe.checkoutOne } });
  fireEvent.change(fields.getByLabelText('Git checkout 2'), { target: { value: recipe.checkoutTwo } });
  fireEvent.change(fields.getByLabelText('Shared folder'), { target: { value: recipe.shared } });
}

function expectCollision(message: HTMLElement, labels: string) {
  expect(message).toHaveTextContent(`${labels} both end in “build”.`);
  expect(message).toHaveTextContent('Choose folders with distinct final directory names');
}

describe('Project checkout names', () => {
  it.each(collidingRoots)('does not POST a recipe with colliding $shape', async ({ checkoutTwo, shared, labels }) => {
    const fixed = { id: 'p', name: 'Project', checkout_one: '/work/build', checkout_two: '/other/Build', shared_folder: '/data/shared' };
    const fetchMock = vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [] }).mockResolvedValueOnce({ ok: true, json: async () => fixed });
    const onSelect = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    render(<ManagedProjects onSelect={onSelect} onInvalidate={() => {}} />);
    await screen.findByRole('combobox');
    fireEvent.click(screen.getByText('Save a Project'));
    const form = screen.getByRole('button', { name: 'Save Project' }).closest('form')!;
    fillRecipe(form, { name: fixed.name, checkoutOne: fixed.checkout_one, checkoutTwo, shared });
    fireEvent.submit(form);
    expectCollision(screen.getByRole('alert'), labels);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(onSelect).not.toHaveBeenCalled();

    fillRecipe(form, { name: fixed.name, checkoutOne: fixed.checkout_one, checkoutTwo: fixed.checkout_two, shared: fixed.shared_folder });
    fireEvent.submit(form);
    await waitFor(() => expect(onSelect).toHaveBeenCalledWith(fixed));
    expect(fetchMock).toHaveBeenLastCalledWith('/api/managed-projects', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ name: fixed.name, checkout_one: fixed.checkout_one, checkout_two: fixed.checkout_two, shared_folder: fixed.shared_folder }),
    }));
    expect(screen.getByText('Enter an objective below and send it to create a Project conversation.')).toBeInTheDocument();
  });

  it.each(collidingRoots)('fences new launch for saved $shape while allowing archive and repair', async ({ checkoutTwo, shared, labels }) => {
    const project = { id: 'p', name: 'Project', checkout_one: '/work/build', checkout_two: checkoutTwo, shared_folder: shared };
    const fixed = { ...project, checkout_two: null, shared_folder: null };
    const fetchMock = vi.fn().mockResolvedValueOnce({ ok: true, json: async () => [project] }).mockResolvedValueOnce({ ok: true, json: async () => fixed });
    const selectionChanged = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    render(<ManagedProjects onSelect={selectionChanged} onInvalidate={() => selectionChanged('launch blocked')} />);
    fireEvent.change(await screen.findByRole('combobox'), { target: { value: 'p' } });
    expectCollision(screen.getByRole('status'), labels);
    expect(selectionChanged.mock.calls).toEqual([[project], ['launch blocked']]);
    expect(screen.getByRole('combobox')).toHaveValue('p');
    fireEvent.click(screen.getByRole('button', { name: 'Archive Project' }));
    expect(screen.getByRole('button', { name: 'Confirm archive' })).toBeEnabled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel archive' }));
    fireEvent.click(screen.getByRole('button', { name: 'Edit Project' }));
    const form = screen.getByRole('button', { name: 'Save changes' }).closest('form')!;
    fireEvent.submit(form);
    expectCollision(screen.getByRole('alert'), labels);
    expect(fetchMock).toHaveBeenCalledTimes(1);

    fillRecipe(form, { name: fixed.name, checkoutOne: fixed.checkout_one, checkoutTwo: '', shared: '' });
    fireEvent.submit(form);
    await waitFor(() => expect(selectionChanged.mock.calls).toEqual([[project], ['launch blocked'], [fixed]]));
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
    expect(screen.getByText('Enter an objective below and send it to create a Project conversation.')).toBeInTheDocument();
    const { id, ...expected } = project;
    expect(fetchMock).toHaveBeenLastCalledWith(`/api/managed-projects/${id}`, expect.objectContaining({
      method: 'PUT', body: JSON.stringify({ expected, replacement: { ...expected, checkout_two: null, shared_folder: null } }),
    }));
  });

  it('shows colliding historical roots unchanged in exact request recovery review', async () => {
    const project = { id: 'p', name: 'Project', checkout_one: '/work/build', checkout_two: '/other/build', shared_folder: '/data/shared' };
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: async () => [project] });
    vi.stubGlobal('fetch', fetchMock);
    render(<ManagedProjectRecoveryReview projectId="p" expectedRoots={[
      ['git_checkout', project.checkout_one], ['git_checkout', project.checkout_two], ['directory', project.shared_folder],
    ]} />);
    fireEvent.click(screen.getByRole('button', { name: 'Review saved and current Project' }));
    expect(await screen.findByText('Git checkout 2: saved /other/build; current /other/build')).toBeInTheDocument();
    expect(screen.getByText(/Restore the original saved recipe and roots before retrying/)).toBeInTheDocument();
    expect(fetchMock.mock.calls).toEqual([['/api/managed-projects']]);
  });
});
