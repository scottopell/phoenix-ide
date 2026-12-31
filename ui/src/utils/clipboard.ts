/**
 * Copy text to the clipboard. Uses navigator.clipboard when available,
 * falls back to a synthetic <textarea> + document.execCommand('copy')
 * for insecure contexts (non-localhost HTTP) where navigator.clipboard
 * is undefined.
 *
 * Returns true on success, false if copying fails or is aborted before fallback.
 */
export async function copyToClipboard(
  text: string,
  signal?: AbortSignal,
  fallbackContainer: HTMLElement = document.body,
): Promise<boolean> {
  if (signal?.aborted) return false;

  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // navigator.clipboard exists but threw (permission denied, doc not
      // focused, etc.). Fall through to the execCommand path.
    }
  }

  if (signal?.aborted || !fallbackContainer.isConnected) return false;

  const focused = document.activeElement;
  const textarea = document.createElement('textarea');
  textarea.value = text;
  textarea.style.position = 'fixed';
  textarea.style.opacity = '0';
  fallbackContainer.appendChild(textarea);
  textarea.select();
  try {
    return document.execCommand('copy');
  } catch {
    return false;
  } finally {
    if (document.activeElement === textarea && focused instanceof HTMLElement) {
      focused.focus({ preventScroll: true });
    }
    textarea.remove();
  }
}
