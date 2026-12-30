const DRAFT_KEY = 'phoenix-new-conversation-draft';
export const LAST_CWD_KEY = 'phoenix-last-cwd';
const MANAGED_RECOVERY_KEY = 'phoenix-managed-recovery-draft';

type ManagedRecoveryDraft = { requestId: string; text: string };

export function readManagedRecoveryDraft(): ManagedRecoveryDraft | null {
  try {
    const value = sessionStorage.getItem(MANAGED_RECOVERY_KEY);
    if (value === null) return null;
    const data: unknown = JSON.parse(value);
    if (data && typeof data === 'object' && 'requestId' in data && typeof data.requestId === 'string'
      && 'text' in data && typeof data.text === 'string') return { requestId: data.requestId, text: data.text };
  } catch { /* unavailable or malformed storage must not become ordinary */ }
  return { requestId: '', text: '' };
}

export function writeRecoveryDraft(text: string, requestId: string | null): void {
  if (requestId === null) localStorage.setItem(DRAFT_KEY, text);
  else sessionStorage.setItem(MANAGED_RECOVERY_KEY, JSON.stringify({ requestId, text }));
}

export function readNewConversationDraft(): string {
  try {
    return readManagedRecoveryDraft()?.text ?? localStorage.getItem(DRAFT_KEY) ?? '';
  } catch (error) {
    console.warn('Error reading new conversation draft from storage:', error);
    return '';
  }
}

export function writeNewConversationDraft(value: string): void {
  try {
    const managed = readManagedRecoveryDraft();
    if (managed) sessionStorage.setItem(MANAGED_RECOVERY_KEY, JSON.stringify({ ...managed, text: value }));
    else if (value) localStorage.setItem(DRAFT_KEY, value);
    else localStorage.removeItem(DRAFT_KEY);
  } catch (error) {
    console.warn('Error saving new conversation draft to storage:', error);
  }
}

export function clearNewConversationDraft(): void {
  if (!readManagedRecoveryDraft()) writeNewConversationDraft('');
}

export function clearManagedRecoveryDraft(requestId: string, text: string): void {
  const managed = readManagedRecoveryDraft();
  try {
    if (managed?.requestId === requestId && managed.text === text) sessionStorage.removeItem(MANAGED_RECOVERY_KEY);
  } catch { /* retaining the marker is safe */ }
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
    const managed = readManagedRecoveryDraft();
    if (managed) sessionStorage.setItem(MANAGED_RECOVERY_KEY, JSON.stringify({ ...managed, text: draft }));
    else localStorage.setItem(DRAFT_KEY, draft);
    localStorage.setItem(LAST_CWD_KEY, cwd);
    return true;
  } catch (error) {
    writeNewConversationDraft(previous);
    console.warn('Error prefilling new conversation:', error);
    return false;
  }
}
