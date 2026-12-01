const DRAFT_KEY = 'phoenix-new-conversation-draft';
export const LAST_CWD_KEY = 'phoenix-last-cwd';

export function readNewConversationDraft(): string {
  try {
    return localStorage.getItem(DRAFT_KEY) ?? '';
  } catch (error) {
    console.warn('Error reading new conversation draft from localStorage:', error);
    return '';
  }
}

export function writeNewConversationDraft(value: string): void {
  try {
    if (value) {
      localStorage.setItem(DRAFT_KEY, value);
    } else {
      localStorage.removeItem(DRAFT_KEY);
    }
  } catch (error) {
    console.warn('Error saving new conversation draft to localStorage:', error);
  }
}

export function clearNewConversationDraft(): void {
  writeNewConversationDraft('');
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
