const DRAFT_KEY = 'phoenix-new-conversation-draft';
export const LAST_CWD_KEY = 'phoenix-last-cwd';
const MANAGED_RECOVERY_KEY = 'phoenix-managed-recovery-draft';

type ManagedRecoveryDraft = { requestId: string; successor?: string; startOverObjective?: string; editObjective?: string; launchedProductId?: string; launchedRoute?: string };

export function readManagedRecoveryDraft(): ManagedRecoveryDraft | null {
  try {
    const value = sessionStorage.getItem(MANAGED_RECOVERY_KEY);
    if (value === null) return null;
    const data: unknown = JSON.parse(value);
    if (data && typeof data === 'object' && 'requestId' in data && typeof data.requestId === 'string'
      && (!('successor' in data) || typeof data.successor === 'string')
      && (!('startOverObjective' in data) || typeof data.startOverObjective === 'string')
      && (!('editObjective' in data) || typeof data.editObjective === 'string')
      && (!('launchedProductId' in data) || typeof data.launchedProductId === 'string')
      && (!('launchedRoute' in data) || (typeof data.launchedRoute === 'string' && data.launchedRoute.startsWith('/') && new URL(data.launchedRoute, 'https://local.invalid').origin === 'https://local.invalid'))) {
      const legacyText = 'text' in data && typeof data.text === 'string' ? data.text : undefined;
      const marker: ManagedRecoveryDraft = { requestId: data.requestId, ...('launchedRoute' in data && typeof data.launchedRoute === 'string' ? { launchedRoute: data.launchedRoute } : {}), ...('launchedProductId' in data && typeof data.launchedProductId === 'string' ? { launchedProductId: data.launchedProductId } : {}), ...('successor' in data && typeof data.successor === 'string' ? { successor: data.successor } : {}), ...('startOverObjective' in data && typeof data.startOverObjective === 'string' ? { startOverObjective: data.startOverObjective } : {}), ...('editObjective' in data && typeof data.editObjective === 'string' ? { editObjective: data.editObjective } : legacyText !== undefined ? { editObjective: legacyText } : {}) };
      return marker;
    }
  } catch { /* unavailable or malformed storage must not become ordinary */ }
  return { requestId: '' };
}

export function writeRecoveryDraft(text: string, requestId: string | null, successor?: string, startOver = false, saveEdit = false, launchedProductId?: string, launchedRoute?: string): void {
  if (requestId === null) localStorage.setItem(DRAFT_KEY, text);
  else sessionStorage.setItem(MANAGED_RECOVERY_KEY, JSON.stringify({ requestId, ...(launchedRoute ? { launchedRoute } : {}), ...(launchedProductId ? { launchedProductId } : {}), ...(successor ? { successor } : {}), ...(startOver ? { startOverObjective: text } : saveEdit ? { editObjective: text } : {}) }));
}

export function readNewConversationDraft(): string {
  try {
    return localStorage.getItem(DRAFT_KEY) ?? '';
  } catch (error) {
    console.warn('Error reading new conversation draft from storage:', error);
    return '';
  }
}

export function writeNewConversationDraft(value: string): void {
  try {
    if (value) localStorage.setItem(DRAFT_KEY, value);
    else localStorage.removeItem(DRAFT_KEY);
  } catch (error) {
    console.warn('Error saving new conversation draft to storage:', error);
  }
}

export function clearNewConversationDraft(): void {
  writeNewConversationDraft('');
}

export function clearManagedRecoveryDraft(requestId: string): void {
  const managed = readManagedRecoveryDraft();
  try {
    if (managed?.requestId === requestId) sessionStorage.removeItem(MANAGED_RECOVERY_KEY);
  } catch { /* retaining the marker is safe */ }
}

export function clearPublishedManagedRecoveryDraft(requestId: string): void {
  const marker = readManagedRecoveryDraft();
  if (marker && (marker.successor ?? marker.requestId) === requestId) clearManagedRecoveryDraft(marker.requestId);
}

const WORKTREE_MARKER = '/.phoenix/worktrees/';

/** The directory to start other work of this conversation's repository in. Its
 *  Phoenix worktree goes away at Close; the checkout holding it stays. The
 *  server decides whether that is a usable checkout. Otherwise the
 *  conversation's own directory. */
export async function repositoryDirectory(
  conversation: { cwd: string; worktree_path?: string | null },
  validateCwd: (path: string) => Promise<{ valid: boolean; is_git: boolean }>,
): Promise<string> {
  const worktree = conversation.worktree_path ?? '';
  const marker = worktree.lastIndexOf(WORKTREE_MARKER);
  if (marker <= 0) return conversation.cwd;
  const candidate = worktree.slice(0, marker);
  try {
    const { valid, is_git } = await validateCwd(candidate);
    return valid && is_git ? candidate : conversation.cwd;
  } catch {
    return conversation.cwd;
  }
}

/** Fill New conversation's unsent draft and directory. Sends nothing.
 *  Returns false, with the previous draft intact, when the browser refuses. */
export function prefillNewConversation(draft: string, cwd: string): boolean {
  const previous = readNewConversationDraft();
  try {
    localStorage.setItem(DRAFT_KEY, draft);
    localStorage.setItem(LAST_CWD_KEY, cwd);
    return true;
  } catch (error) {
    writeNewConversationDraft(previous);
    console.warn('Error prefilling new conversation:', error);
    return false;
  }
}
