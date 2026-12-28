/**
 * Shared local/server file path parsing and normalization utilities.
 *
 * Kept dependency-free so link classification, prose linkification, Markdown
 * sanitization, and viewers share one exact syntax contract (REQ-CONV-002).
 * Path-shape recognition only identifies candidates; the server remains the
 * authority on whether the resolved path is allowlisted and viewer-openable.
 */

// Includes viewer-openable text, code, and image extensions kept in sync with
// `FileViewerKind::for_path` on the server.
export const FILE_EXTENSIONS =
  'md|markdown|rs|ts|tsx|js|jsx|py|go|json|yaml|yml|toml|txt|css|scss|html|htm|vue|svelte|sh|bash|sql|graphql|proto|xml|ini|env|conf|cfg|lock|c|h|cpp|hpp|java|kt|swift|rb|php|ex|exs|hs|ml|zig|scala|mod|sum|png|jpg|jpeg|gif|svg|webp|ico|bmp|tiff|tif';

// Core path without line/range suffix:
//   1. Absolute multi-segment paths: /foo/bar (no extension required)
//   2. Relative paths with extension: ./file.ext, ../dir/file.ext
//   3. Project-relative paths with extension: src/api/mod.rs
const FILE_PATH_CORE_PATTERN =
  '(?:' +
  '(?:\\/[\\w.-]+(?:\\/[\\w.-]+)+)' +
  '|' +
  '(?:\\.\\.\\/[\\w./-]+|\\.\\/[\\w./-]+)\\.(?:' + FILE_EXTENSIONS + ')' +
  '|' +
  '(?:[\\w.-]+\\/[\\w./-]+)\\.(?:' + FILE_EXTENSIONS + ')' +
  ')';

// Optional line / line:col / line-endLine / #Lline / #Lline-LendLine anchor.
const FILE_LINE_SUFFIX_PATTERN =
  '(?::(\\d+)(?::\\d+|-(\\d+))?|#L(\\d+)(?:-L?(\\d+))?)';

export const FILE_PATH_PATTERN = `${FILE_PATH_CORE_PATTERN}${FILE_LINE_SUFFIX_PATTERN}?`;

export const FILE_PATH_REGEX = new RegExp(
  '(?:^|(?<=[\\s`"\'(\\[]))' + FILE_PATH_PATTERN + '(?=[\\s`"\'\\)\\],:;!?]|\\.(?=[\\s\\)\\]]|$)|$)',
  'g',
);

const BARE_FILENAME_PATTERN = `[\\w-]+(?:\\.[\\w-]+)*\\.(?:${FILE_EXTENSIONS})`;

const WHOLE_FILE_PATH_REGEX = new RegExp(
  `^(${FILE_PATH_CORE_PATTERN}|${BARE_FILENAME_PATTERN})(?:${FILE_LINE_SUFFIX_PATTERN})?$`,
  'i',
);

const DOCUMENT_RELATIVE_FILE_REGEX = new RegExp(
  `^((?:\\.{1,2}\\/)?[\\w.-]+(?:\\/[\\w.-]+)*\\.(?:${FILE_EXTENSIONS}))(?:${FILE_LINE_SUFFIX_PATTERN})?$`,
  'i',
);

export const BARE_FILENAME_LINE_REGEX = new RegExp(
  `^${BARE_FILENAME_PATTERN}:\\d+(?::\\d+|-\\d+)?$`,
  'i',
);

const EXCLUDED_SERVER_HTTP_PATH_REGEX = /^\/(?:api|preview|assets|share)(?:\/|$)/i;

export interface ParsedFilePathTarget {
  filePath: string;
  line?: number | undefined;
  endLine?: number | undefined;
}

export function isExcludedServerHttpPath(path: string): boolean {
  return EXCLUDED_SERVER_HTTP_PATH_REGEX.test(path);
}

function parseLineNumbers(
  colonStart: string | undefined,
  colonEnd: string | undefined,
  hashStart: string | undefined,
  hashEnd: string | undefined,
): { line?: number; endLine?: number } {
  const rawStart = colonStart ?? hashStart;
  if (!rawStart) return {};
  const start = Number.parseInt(rawStart, 10);
  if (!Number.isSafeInteger(start) || start <= 0) return {};
  const rawEnd = colonEnd ?? hashEnd;
  if (!rawEnd) return { line: start };
  const end = Number.parseInt(rawEnd, 10);
  if (!Number.isSafeInteger(end) || end < start) return { line: start };
  return { line: start, endLine: end };
}

/**
 * Parse a complete string as a recognized local/server file path with an
 * optional `:line`, `:line:col`, `:line-end`, `#Lline`, or `#Lline-Lend` suffix.
 */
export function parseFilePathTarget(value: string): ParsedFilePathTarget | null {
  const match = WHOLE_FILE_PATH_REGEX.exec(value);
  if (!match?.[1]) return null;
  const filePath = match[1];
  if (filePath === '.' || filePath === '..') return null;
  if (isExcludedServerHttpPath(filePath)) return null;
  const lines = parseLineNumbers(match[2], match[3], match[4], match[5]);
  return {
    filePath,
    ...(lines.line !== undefined ? { line: lines.line } : {}),
    ...(lines.endLine !== undefined ? { endLine: lines.endLine } : {}),
  };
}

/**
 * Whether a complete string has one of the local-path shapes recognized in
 * conversation prose (including optional line/range suffix).
 */
export function isConversationFilePath(value: string): boolean {
  return parseFilePathTarget(value) !== null;
}

/**
 * Normalize a POSIX path by collapsing `.` and `..` segments and duplicate slashes.
 */
export function normalizePosixPath(path: string): string {
  const isAbsolute = path.startsWith('/');
  const parts = path.split('/');
  const stack: string[] = [];
  for (const part of parts) {
    if (!part || part === '.') continue;
    if (part === '..') {
      if (stack.length > 0 && stack[stack.length - 1] !== '..') {
        stack.pop();
      } else if (!isAbsolute) {
        stack.push('..');
      }
      continue;
    }
    stack.push(part);
  }
  return `${isAbsolute ? '/' : ''}${stack.join('/')}` || (isAbsolute ? '/' : '.');
}

/**
 * Join a root directory and a relative or absolute file path into a clean
 * absolute POSIX path.
 */
export function resolveFilePathAgainstRoot(filePath: string, rootDir: string): string {
  if (filePath.startsWith('/')) return normalizePosixPath(filePath);
  const trimmedRoot = rootDir.endsWith('/') ? rootDir.slice(0, -1) : rootDir;
  return normalizePosixPath(`${trimmedRoot}/${filePath}`);
}

/**
 * Resolve a Markdown document-relative link (e.g. `other.md`, `./notes.md`,
 * `../shared/spec.md#L12`) against the directory of the currently viewed file.
 */
export function resolveRelativeDocumentPath(
  baseFilePath: string,
  relativeHref: string,
): ParsedFilePathTarget | null {
  if (!baseFilePath.startsWith('/')) return null;
  if (
    !relativeHref
    || relativeHref.startsWith('/')
    || relativeHref.startsWith('#')
    || relativeHref.startsWith('?')
    || (/^[a-z][a-z0-9+.-]*:/i.test(relativeHref) && !BARE_FILENAME_LINE_REGEX.test(relativeHref))
  ) {
    return null;
  }
  const match = DOCUMENT_RELATIVE_FILE_REGEX.exec(relativeHref);
  if (!match?.[1]) return null;
  const lastSlash = baseFilePath.lastIndexOf('/');
  const baseDir = lastSlash > 0 ? baseFilePath.slice(0, lastSlash) : '/';
  const resolved = normalizePosixPath(`${baseDir}/${match[1]}`);
  if (isExcludedServerHttpPath(resolved)) return null;
  const lines = parseLineNumbers(match[2], match[3], match[4], match[5]);
  return {
    filePath: resolved,
    ...(lines.line !== undefined ? { line: lines.line } : {}),
    ...(lines.endLine !== undefined ? { endLine: lines.endLine } : {}),
  };
}

function encodePreviewSegment(segment: string): string {
  try {
    return encodeURIComponent(decodeURIComponent(segment));
  } catch {
    return encodeURIComponent(segment);
  }
}

/**
 * Build a properly percent-encoded `/preview/...` URL for an absolute path.
 */
export function encodedPreviewUrlForAbsolutePath(path: string): string {
  return `/preview${path.split('/').map(encodePreviewSegment).join('/')}`;
}
