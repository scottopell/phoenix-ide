import { ApiResponseError } from '../../api';

export interface PrivateProjectRoot {
  kind: 'git_checkout' | 'directory';
  location: string;
}

export interface PrivateProject {
  id: string;
  name: string;
  roots: PrivateProjectRoot[];
  members: { product_conversation_id: string; title: string }[];
}

export interface PrivateProjectMembership {
  project_id: string;
  archived: boolean;
  name: string;
  cwd: string;
  roots: (PrivateProjectRoot & { exposure_path: string })[];
}

const base = '/api/private-projects';

async function readJson<T>(response: Response): Promise<T> {
  if (!response.ok) {
    const detail = await response.json().catch(() => null) as { error?: string } | null;
    throw new ApiResponseError(detail?.error ?? 'Project request failed.', response.status);
  }
  return response.json();
}

export async function privateProjectsEnabled(signal: AbortSignal): Promise<boolean> {
  const response = await fetch(`${base}/capability`, { signal });
  if (!response.ok) return false;
  const capability = await readJson<{ enabled?: boolean }>(response);
  return capability.enabled === true;
}

export async function listPrivateProjects(signal: AbortSignal): Promise<PrivateProject[]> {
  return readJson(await fetch(base, { signal }));
}

export async function savePrivateProject(name: string, roots: PrivateProjectRoot[]): Promise<PrivateProject> {
  return readJson(await fetch(base, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name, roots }),
  }));
}

export async function editPrivateProjectBlueprint(projectId: string, roots: PrivateProjectRoot[]): Promise<PrivateProject> {
  return readJson(await fetch(`${base}/${encodeURIComponent(projectId)}/blueprint`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ roots }),
  }));
}

export async function archivePrivateProject(projectId: string): Promise<void> {
  const response = await fetch(`${base}/${encodeURIComponent(projectId)}/archive`, { method: 'POST' });
  if (!response.ok) await readJson(response);
}

export async function readPrivateProjectMembership(productId: string, signal: AbortSignal): Promise<PrivateProjectMembership | null> {
  const response = await fetch(`${base}/membership/${encodeURIComponent(productId)}`, { signal });
  if (response.status === 404) return null;
  return readJson(response);
}
