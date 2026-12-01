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

/** A conversation's worktree goes away at Close; its repository stays. */
export function repositoryDirectory(cwd: string): string {
  const marker = cwd.indexOf('/.phoenix/worktrees/');
  return marker > 0 ? cwd.slice(0, marker) : cwd;
}

/** Fill New conversation's unsent draft and directory. Sends nothing.
 *  Returns false, with the previous draft intact, when the browser refuses. */
export function prefillNewConversation(draft: string, cwd: string): boolean {
  const previous = readNewConversationDraft();
  try {
    localStorage.setItem(DRAFT_KEY, draft);
    localStorage.setItem(LAST_CWD_KEY, repositoryDirectory(cwd));
    return true;
  } catch (error) {
    writeNewConversationDraft(previous);
    console.warn('Error prefilling new conversation:', error);
    return false;
  }
}
