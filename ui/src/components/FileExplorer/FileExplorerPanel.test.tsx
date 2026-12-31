// FileExplorerPanel detail navigation owns Tasks/Skills panel UI state. These
// tests lock the Back path to restore the same expanded group context instead
// of remounting both sections from defaults.

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { FileExplorerPanel } from './FileExplorerPanel';
import { FileExplorerProvider } from './FileExplorerContext';
import { ViewerSlotProvider, useViewerSlotData } from '../../contexts/ViewerSlotContext';
import { ConversationProvider } from '../../conversation';
import { api } from '../../api';
import type { SkillEntry, TaskEntry } from '../../api';

vi.mock('./FileTree', () => ({
  FileTree: ({ refreshKey }: { refreshKey?: number }) => (
    <div data-testid="file-tree" data-refresh-key={refreshKey} />
  ),
}));

vi.mock('../McpStatusPanel', () => ({
  McpStatusPanel: () => <div data-testid="mcp-panel" />,
}));

vi.mock('../WorkScopePanel', () => ({
  WorkScopeSection: ({ executionCapable, scopeKey }: { executionCapable?: boolean; scopeKey: string }) => (
    <div data-testid="work-scope" data-execution-capable={String(executionCapable)} data-scope-key={scopeKey} />
  ),
}));

vi.mock('../useWorkScopeSeed', () => ({
  useSeededLiveCount: () => 0,
}));

vi.mock('../workScopeHelpers', () => ({
  workScopeLiveCount: () => 0,
}));

vi.mock('../../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../api')>();
  return {
    ...actual,
    api: {
      ...actual.api,
      getConversationTaskCount: vi.fn(),
      listConversationTasks: vi.fn(),
      listConversationSkills: vi.fn(),
      listConversations: vi.fn().mockResolvedValue([]),
      getConversationGitStatus: vi.fn(),
    },
  };
});

const tasks: TaskEntry[] = [
  task('10001', 'ready', 'ready-one'),
  task('10002', 'blocked', 'blocked-one'),
  task('10003', 'done', 'done-one'),
];

const skills: SkillEntry[] = [
  skill('builtin-one', 'builtin', '/builtin/skills/builtin-one/SKILL.md'),
  skill('project-one', 'project', '/repo/project/.agents/skills/project-one/SKILL.md'),
];

function task(id: string, status: string, slug: string): TaskEntry {
  return { id, priority: 'p2', status, slug, path: `/repo/tasks/${id}-p2-${status}--${slug}.md` };
}

function skill(name: string, source: string, path: string): SkillEntry {
  return { name, description: `${name} description`, source, path };
}

function ViewerProbe() {
  const slot = useViewerSlotData();
  return slot.kind === 'diff' ? <div>{`${slot.target} diff (${slot.presentation})`}</div> : null;
}

function renderPanel(conversationId = 'conv-1', canOpenWorkspaceDiff = true, collapsed = false, executionCapable?: boolean, coordinatorHome = false) {
  return render(
    <MemoryRouter initialEntries={['/c/slug']}>
      <ConversationProvider>
        <ViewerSlotProvider scopeKey={conversationId} browserSessionActive={false}>
          <ViewerProbe />
          <FileExplorerProvider>
            <FileExplorerPanel
              collapsed={collapsed}
              onToggle={() => {}}
              rootPath={coordinatorHome ? "/data/coordinator" : "/repo"}
              grounding={coordinatorHome ? { kind: "coordinator_home", workScopeId: "owned-home" } : { kind: 'ordinary' }}
              conversationId={conversationId}
              showToast={() => {}}
              showError={() => {}}
              branchName="main"
              activeSlug="slug"
              canOpenWorkspaceDiff={canOpenWorkspaceDiff}
              workScopeKey="work:attached-1"
              executionCapable={executionCapable ?? false}
            />
          </FileExplorerProvider>
        </ViewerSlotProvider>
      </ConversationProvider>
    </MemoryRouter>,
  );
}

beforeEach(() => {
  vi.mocked(api.getConversationTaskCount).mockResolvedValue({ active: 2, closed: 1, blocked: 1, current: false });
  vi.mocked(api.listConversationTasks).mockResolvedValue({ tasks });
  vi.mocked(api.listConversationSkills).mockResolvedValue({ skills });
  vi.mocked(api.getConversationGitStatus).mockResolvedValue({ kind: 'non_git' });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
    ok: true,
    json: () => Promise.resolve({ kind: 'text', content: '# detail' }),
  }));
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe('FileExplorerPanel load capability forwarding', () => {
  it('defaults fixture/replay direct consumers to false and forwards only explicit capability', () => {
    const rendered = renderPanel();
    expect(screen.getByTestId('work-scope').getAttribute('data-execution-capable')).toBe('false');
    rendered.unmount();
    renderPanel('conv-1', true, false, true);
    expect(screen.getByTestId('work-scope').getAttribute('data-execution-capable')).toBe('true');
    expect(screen.getByTestId('work-scope').getAttribute('data-scope-key')).toBe('work:attached-1');
  });
});

describe('FileExplorerPanel grounding detail navigation', () => {
  it('browses files without requesting Git status and keeps the standalone diff action', async () => {
    renderPanel();
    await waitFor(() => expect(api.getConversationTaskCount).toHaveBeenCalled());
    expect(screen.getByTestId('file-tree')).toBeInTheDocument();
    expect(screen.queryByText('Git')).not.toBeInTheDocument();
    expect(api.getConversationGitStatus).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Open Workspace Diff' }));
    expect(await screen.findByText('workspace diff (fullscreen)')).toBeInTheDocument();
  });

  it('does not offer diff without the existing workspace capability', () => {
    renderPanel('conv-1', false);
    expect(screen.queryByRole('button', { name: 'Open Workspace Diff' })).not.toBeInTheDocument();
  });

  it('advances the file-tree refresh signal when Refresh is clicked', async () => {
    renderPanel();
    await waitFor(() => {
      expect(api.getConversationTaskCount).toHaveBeenCalled();
      expect(api.listConversationSkills).toHaveBeenCalled();
    });

    const tree = screen.getByTestId('file-tree');
    const initialRefreshKey = Number(tree.getAttribute('data-refresh-key'));

    fireEvent.click(screen.getByRole('button', { name: 'Refresh file tree' }));

    await waitFor(() => {
      expect(tree).toHaveAttribute('data-refresh-key', String(initialRefreshKey + 1));
    });
    expect(api.getConversationGitStatus).not.toHaveBeenCalled();
  });

  it('keeps Tasks expanded and preserves task group state after Back', async () => {
    renderPanel();

    fireEvent.click(screen.getByRole('button', { name: /Tasks/ }));
    await screen.findByRole('button', { name: (_, el) => el?.classList.contains('tasks-group-header') === true && el.textContent?.includes('blocked') === true });

    fireEvent.click(screen.getByRole('button', { name: (_, el) => el?.classList.contains('tasks-group-header') === true && el.textContent?.includes('ready') === true }));
    expect(screen.queryByText('ready-one')).not.toBeInTheDocument();

    fireEvent.click(screen.getByText('blocked-one'));
    await screen.findByRole('button', { name: /Back/ });
    fireEvent.click(screen.getByRole('button', { name: /Back/ }));

    const tasksHeader = screen.getByRole('button', { name: /Tasks/ });
    expect(tasksHeader).toHaveAttribute('aria-expanded', 'true');
    expect(await screen.findByText('blocked-one')).toBeInTheDocument();
    expect(screen.queryByText('ready-one')).not.toBeInTheDocument();
  });

  it('keeps Skills expanded and preserves skill group state after Back', async () => {
    renderPanel();

    fireEvent.click(screen.getByRole('button', { name: /Skills/ }));
    await screen.findByText('/project-one');

    fireEvent.click(screen.getByRole('button', { name: (_, el) => el?.classList.contains('skill-group-header') === true && el.textContent?.includes('Built-in') === true }));
    expect(screen.queryByText('/builtin-one')).not.toBeInTheDocument();

    fireEvent.click(screen.getByText('/project-one'));
    await screen.findByRole('button', { name: /Back/ });
    fireEvent.click(screen.getByRole('button', { name: /Back/ }));

    const skillsHeader = screen.getByRole('button', { name: /Skills/ });
    expect(skillsHeader).toHaveAttribute('aria-expanded', 'true');
    expect(await screen.findByText('/project-one')).toBeInTheDocument();
    expect(screen.queryByText('/builtin-one')).not.toBeInTheDocument();
  });

  it('resets task and skill panel state when conversation changes', async () => {
    const { rerender } = renderPanel('conv-1');

    fireEvent.click(screen.getByRole('button', { name: /Tasks/ }));
    await screen.findByRole('button', { name: (_, el) => el?.classList.contains('tasks-group-header') === true && el.textContent?.includes('blocked') === true });
    fireEvent.click(screen.getByRole('button', { name: (_, el) => el?.classList.contains('tasks-group-header') === true && el.textContent?.includes('ready') === true }));
    expect(screen.queryByText('ready-one')).not.toBeInTheDocument();

    rerender(
      <MemoryRouter initialEntries={['/c/other']}>
        <ConversationProvider>
          <ViewerSlotProvider scopeKey="conv-2" browserSessionActive={false}>
            <FileExplorerProvider>
              <FileExplorerPanel
                collapsed={false}
                onToggle={() => {}}
                rootPath="/repo"
                conversationId="conv-2"
                showToast={() => {}}
                showError={() => {}}
                branchName="main"
                activeSlug="other"
              />
            </FileExplorerProvider>
          </ViewerSlotProvider>
        </ConversationProvider>
      </MemoryRouter>,
    );

    const tasksHeader = screen.getByRole('button', { name: /Tasks/ });
    expect(tasksHeader).toHaveAttribute('aria-expanded', 'false');

    fireEvent.click(tasksHeader);
    await waitFor(() => expect(api.listConversationTasks).toHaveBeenCalledWith('conv-2', expect.any(AbortSignal)));
    expect(await screen.findByText('ready-one')).toBeInTheDocument();

    const skillsHeader = screen.getByRole('button', { name: /Skills/ });
    expect(skillsHeader).toHaveAttribute('aria-expanded', 'false');
    expect(within(skillsHeader).getByText('Skills')).toBeInTheDocument();
  });
});


describe('Coordinator home grounding', () => {
  it('shows server home and explicit scope, browses files without project/retirement/Git authority', async () => {
    renderPanel('global', false, false, false, true);
    expect(screen.getByText('Coordinator home')).toBeInTheDocument();
    expect(screen.getByText('/data/coordinator')).toBeInTheDocument();
    expect(screen.getByText('Scope: owned-home')).toBeInTheDocument();
    expect(screen.getByTestId('file-tree')).toBeInTheDocument();
    expect(screen.queryByTestId('work-scope')).not.toBeInTheDocument();
    expect(screen.queryByText('Tasks')).not.toBeInTheDocument();
    expect(screen.queryByText('Git')).not.toBeInTheDocument();
    expect(screen.queryByText('no branch')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Refresh file tree' }));
    expect(api.getConversationGitStatus).not.toHaveBeenCalled();
    expect(api.getConversationTaskCount).not.toHaveBeenCalled();
  });
});
