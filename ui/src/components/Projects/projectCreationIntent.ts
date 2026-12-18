import type { ProductCreationWorkspace } from '../../generated/ProductCreationWorkspace';
import type { ProjectSummary } from './ProjectGroups';

export const DEFAULT_PROJECT_WORKSPACE: ProductCreationWorkspace = 'managed_worktree';

export interface ProjectCreationOption extends ProjectSummary {
  rootKind: 'has_git' | 'all_non_git' | 'unknown';
}

export interface ProjectCreationSelection {
  projectId: string;
  workspace?: ProductCreationWorkspace;
}

type ProjectCreationIntent =
  | { projectId: string; workspace: ProductCreationWorkspace }
  | { projectId: string; workspace?: never };

export function selectedProject(projects: readonly ProjectCreationOption[], selection: ProjectCreationSelection | null) {
  return projects.find(project => !project.archived && project.id === selection?.projectId);
}

export function getProjectCreationIntent(
  projects: readonly ProjectCreationOption[],
  selection: ProjectCreationSelection | null,
): ProjectCreationIntent | null {
  const project = selectedProject(projects, selection);
  if (!project || project.rootKind === 'unknown') return null;
  if (project.rootKind === 'all_non_git') return { projectId: project.id };
  return { projectId: project.id, workspace: selection?.workspace ?? DEFAULT_PROJECT_WORKSPACE };
}
