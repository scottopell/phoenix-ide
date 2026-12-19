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

interface ProjectMemberCapture {
  id: string;
  requestId: string;
  roots: { kind: 'managed_git' | 'shared_folder'; location: string }[];
}

export type PendingProjectMember = ProjectMemberCapture & { status: 'pending' };
export type ProjectMember = PendingProjectMember | (ProjectMemberCapture & {
  status: 'published';
  slug: string;
});

const base = '/api/test/projects';

async function readJson<T>(response: Response): Promise<T> {
  if (!response.ok) {
    const body = await response.json().catch(() => null) as { error?: string } | null;
    throw new Error(body?.error ?? `Project blueprint request failed (${response.status}).`);
  }
  return response.json();
}

export async function blueprintQualificationEnabled(signal: AbortSignal): Promise<boolean> {
  const response = await fetch(`${base}/capability`, { signal });
  if (!response.ok) return false;
  return (await readJson<{ enabled?: boolean }>(response)).enabled === true;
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

export async function listProjectMembers(projectId: string, signal: AbortSignal): Promise<{ members: ProjectMember[] }> {
  return readJson(await fetch(membersPath(projectId), { signal }));
}

export async function requestProjectMember(projectId: string, requestId: string): Promise<PendingProjectMember> {
  return readJson(await fetch(membersPath(projectId), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ requestId }),
  }));
}
