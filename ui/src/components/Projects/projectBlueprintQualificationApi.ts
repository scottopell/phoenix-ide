export interface ProjectRoot {
  kind: 'git_checkout' | 'directory';
  location: string;
}

interface ProjectBlueprintDraft {
  name: string;
  roots: ProjectRoot[];
}

export interface ProjectBlueprint extends ProjectBlueprintDraft {
  id: string;
}

export type ProjectWorkspace = 'managed_worktree' | 'use_this_checkout';

interface ProjectMemberCapture {
  workspace: ProjectWorkspace;
  id: string;
  requestId: string;
  roots: { kind: 'managed_git' | 'direct_git' | 'shared_folder'; location: string }[];
}

export type PendingProjectMember = ProjectMemberCapture & { status: 'pending' };
export type ProjectMember = PendingProjectMember | (ProjectMemberCapture & {
  status: 'published';
  slug: string;
});

const base = '/api/test/projects';

export class ProjectMemberRejection extends Error {}

async function readJson<T>(response: Response): Promise<T> {
  if (!response.ok) {
    const body = await response.json().catch(() => null) as { error?: string } | null;
    throw new Error(body?.error ?? `Project blueprint request failed (${response.status}).`);
  }
  return response.json();
}

export async function blueprintQualificationEnabled(signal: AbortSignal): Promise<{ enabled: boolean; direct: boolean }> {
  const response = await fetch(`${base}/capability`, { signal });
  if (!response.ok) return { enabled: false, direct: false };
  const capability = await readJson<{ enabled?: boolean; direct?: boolean }>(response);
  return { enabled: capability.enabled === true, direct: capability.direct === true };
}

export async function saveProjectBlueprint(draft: ProjectBlueprintDraft): Promise<ProjectBlueprint> {
  return readJson(await fetch(`${base}/blueprints`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(draft),
  }));
}

export async function readProjectBlueprint(id: string, signal: AbortSignal): Promise<ProjectBlueprint> {
  return readJson(await fetch(`${base}/blueprints/${encodeURIComponent(id)}`, { signal }));
}

export async function replaceProjectBlueprintRoots(id: string, roots: ProjectRoot[]): Promise<ProjectBlueprint> {
  return readJson(await fetch(`${base}/blueprints/${encodeURIComponent(id)}`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ roots }),
  }));
}

export async function listProjectBlueprints(signal: AbortSignal): Promise<{ projects: ProjectBlueprint[] }> {
  return readJson(await fetch(`${base}/blueprints`, { signal }));
}

export async function archiveProjectBlueprint(id: string): Promise<void> {
  const response = await fetch(`${base}/blueprints/${encodeURIComponent(id)}/archive`, { method: 'POST' });
  if (!response.ok) await readJson(response);
}

function membersPath(projectId: string): string {
  return `${base}/blueprints/${encodeURIComponent(projectId)}/members`;
}

function isProjectMember(value: unknown): value is ProjectMember {
  if (!value || typeof value !== 'object') return false;
  const member = value as Partial<ProjectMember>;
  return typeof member.requestId === 'string' && member.requestId.trim().length > 0
    && typeof member.id === 'string' && member.id.trim().length > 0
    && (member.workspace === 'managed_worktree' || member.workspace === 'use_this_checkout')
    && Array.isArray(member.roots) && member.roots.length > 0
    && member.roots.every(root => root !== null && typeof root === 'object'
      && (root.kind === 'shared_folder'
        || (root.kind === 'managed_git' && member.workspace === 'managed_worktree')
        || (root.kind === 'direct_git' && member.workspace === 'use_this_checkout'))
      && typeof root.location === 'string' && root.location.trim().length > 0)
    && (member.status === 'pending' || (member.status === 'published'
      && typeof member.slug === 'string' && member.slug.trim().length > 0));
}

export async function listProjectMembers(projectId: string, signal?: AbortSignal): Promise<{ members: ProjectMember[] }> {
  const body = await readJson<{ members?: unknown }>(await fetch(membersPath(projectId), { signal: signal ?? null }));
  if (!Array.isArray(body?.members) || !body.members.every(isProjectMember)) {
    throw new Error('Invalid Project member inventory.');
  }
  return { members: body.members };
}

export async function requestProjectMember(projectId: string, requestId: string, workspace: ProjectWorkspace, objective?: string): Promise<ProjectMember> {
  const path = objective ? `/api/private/projects/${encodeURIComponent(projectId)}/members` : membersPath(projectId);
  const response = await fetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(workspace === 'use_this_checkout' ? { requestId, workspace, ...(objective ? { objective } : {}) } : { requestId }),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null) as { error?: string; notAccepted?: boolean } | null;
    const message = body?.error ?? `Project member request failed (${response.status}).`;
    if (response.status === 404 && body?.notAccepted === true) {
      throw new ProjectMemberRejection(message);
    }
    throw new Error(message);
  }
  const member = await response.json() as Partial<ProjectMember> | null;
  if (!isProjectMember(member) || member.requestId !== requestId || member.workspace !== workspace) {
    throw new Error('Invalid Project member receipt.');
  }
  return member as ProjectMember;
}
