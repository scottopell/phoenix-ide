/**
 * Shared local/server file path parsing and normalization utilities.
 *
 * Kept dependency-free so link classification, prose linkification, Markdown
 * sanitization, and viewers share one exact syntax contract (REQ-CONV-002).
 * Path-shape recognition only identifies candidates; the server remains the
 * authority on whether the resolved path is allowlisted and viewer-openable
 * (`FileViewerKind::for_path` + UTF-8 text validation).
 */

export const KNOWN_EXTENSIONLESS_FILES: readonly string[] = [
  'Makefile',
  'Dockerfile',
  'Justfile',
  'README',
  'LICENSE',
  'CHANGELOG',
  'NOTICE',
  'AUTHORS',
  'Gemfile',
  'Rakefile',
  'Brewfile',
  'Procfile',
  'Vagrantfile',
  'BUILD',
  'WORKSPACE',
];

const KNOWN_EXTENSIONLESS_FILE_SET = new Set(KNOWN_EXTENSIONLESS_FILES);

const PATH_SEGMENT_RE = /^[A-Za-z0-9_.+-]+$/;
const DOTFILE_NAME_RE = /^\.[A-Za-z][A-Za-z0-9_-]*(?:\.[A-Za-z0-9_-]+)*$/;
const FILE_EXTENSION_RE = /^[A-Za-z0-9_+]{1,20}$/;
const HAS_ASCII_LETTER_RE = /[A-Za-z]/;
const POSITIVE_INT_RE = /^[1-9]\d*$/;
const HASH_LINE_RE = /^L([1-9]\d*)(?:C[1-9]\d*)?(?:-L?([1-9]\d*)(?:C[1-9]\d*)?)?$/;

// Optional line / line:col / line-endLine / #Lline[Ccol][-L?endLine[Ccol]] anchor.
const FILE_LINE_SUFFIX_PATTERN =
  '(?::([1-9]\\d*)(?::[1-9]\\d*|-([1-9]\\d*))?|#L([1-9]\\d*)(?:C[1-9]\\d*)?(?:-L?([1-9]\\d*)(?:C[1-9]\\d*)?)?)';

// Prose/inline-code auto-linkification stays conservative: it NEVER matches bare
// single-segment words without a slash (so code identifiers like `self.value` or
// `obj.method` are never linkified), while supporting any slash-containing path
// with a plausible extension, dotfile, or known extensionless filename (e.g.
// `./main.blood`, `../../other-repo/specs/bedrock/bedrock.allium#L1788`,
// `specs/bedrock/bedrock.allium:1788`, `/example/project/turn/main.blood`).
const PROSE_GENERIC_EXT_PATTERN = '(?=[A-Za-z0-9_+]{1,20}(?![A-Za-z0-9_+]))[A-Za-z0-9_+]*[A-Za-z][A-Za-z0-9_+]*';
const PROSE_KNOWN_FILES_PATTERN = KNOWN_EXTENSIONLESS_FILES.join('|');
const PROSE_FILENAME_PATTERN =
  `(?:[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*\\.${PROSE_GENERIC_EXT_PATTERN}|\\.[A-Za-z][A-Za-z0-9_-]*(?:\\.[A-Za-z0-9_-]+)*|(?:${PROSE_KNOWN_FILES_PATTERN}))`;

// Single linear-time relative branch covers `./`, `../`, `../../`, and `dir/file.ext`
// without overlapping prefixes that could trigger quadratic backtracking.
const PROSE_FILE_PATH_CORE_PATTERN =
  '(?:' +
  '(?:\\/[A-Za-z0-9_.+-]+(?:\\/[A-Za-z0-9_.+-]*[A-Za-z0-9_+-])+)' +
  '|' +
  `(?:(?:[A-Za-z0-9_.+-]+\\/)+${PROSE_FILENAME_PATTERN})` +
  ')';

export const FILE_PATH_PATTERN = `${PROSE_FILE_PATH_CORE_PATTERN}${FILE_LINE_SUFFIX_PATTERN}?`;

export const FILE_PATH_REGEX = new RegExp(
  '(?:^|(?<=[\\s`"\'(\\[]))' + FILE_PATH_PATTERN + '(?=[\\s`"\'\\)\\],:;!?]|\\.(?=[\\s\\)\\]]|$)|$)',
  'g',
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

/**
 * Whether a single path segment looks like a plausible filename (known extensionless
 * file, dotfile like `.gitignore`, or `<stem>.<ext>` whose extension contains at
 * least one ASCII letter — accepting niche source extensions like `.blood` and
 * `.allium` while rejecting numeric versions like `1.2`, `..md`, or bare `www.*`).
 */
export function isFileNameCandidate(segment: string, isBareSingleSegment: boolean): boolean {
  if (!segment || segment === '.' || segment === '..' || !PATH_SEGMENT_RE.test(segment)) {
    return false;
  }
  if (KNOWN_EXTENSIONLESS_FILE_SET.has(segment)) {
    return true;
  }
  if (DOTFILE_NAME_RE.test(segment)) {
    return true;
  }
  const lastDot = segment.lastIndexOf('.');
  if (lastDot <= 0 || lastDot === segment.length - 1) {
    return false;
  }
  const stem = segment.slice(0, lastDot);
  const ext = segment.slice(lastDot + 1);
  if (stem.startsWith('.') || stem.endsWith('.') || !/[A-Za-z0-9_-]/.test(stem)) {
    return false;
  }
  if (!FILE_EXTENSION_RE.test(ext) || !HAS_ASCII_LETTER_RE.test(ext)) {
    return false;
  }
  if (isBareSingleSegment && segment.toLowerCase().startsWith('www.')) {
    return false;
  }
  return true;
}

function parsePositiveInt(raw: string): number | undefined {
  if (!POSITIVE_INT_RE.test(raw)) return undefined;
  const parsed = Number.parseInt(raw, 10);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : undefined;
}

function parseColonLineSuffix(value: string): { corePath: string; line?: number; endLine?: number } | null {
  const firstColon = value.indexOf(':');
  if (firstColon === -1) {
    return { corePath: value };
  }
  const corePath = value.slice(0, firstColon);
  const suffix = value.slice(firstColon + 1);
  if (!corePath || !suffix || corePath.includes(':')) return null;

  const secondColon = suffix.indexOf(':');
  if (secondColon !== -1) {
    const line = parsePositiveInt(suffix.slice(0, secondColon));
    const col = parsePositiveInt(suffix.slice(secondColon + 1));
    if (line === undefined || col === undefined) return null;
    return { corePath, line };
  }

  const dash = suffix.indexOf('-');
  if (dash !== -1) {
    const start = parsePositiveInt(suffix.slice(0, dash));
    const end = parsePositiveInt(suffix.slice(dash + 1));
    if (start === undefined || end === undefined || end < start) return null;
    return { corePath, line: start, endLine: end };
  }

  const line = parsePositiveInt(suffix);
  if (line === undefined) return null;
  return { corePath, line };
}

function splitPathAndAnchor(value: string): { corePath: string; line?: number; endLine?: number } | null {
  if (!value || value.startsWith('//') || value.includes('?') || value.includes('\\')) {
    return null;
  }
  const hashIndex = value.indexOf('#');
  const beforeHash = hashIndex === -1 ? value : value.slice(0, hashIndex);
  const hash = hashIndex === -1 ? undefined : value.slice(hashIndex + 1);

  let hashLine: number | undefined;
  let hashEndLine: number | undefined;
  if (hash !== undefined) {
    const match = HASH_LINE_RE.exec(hash);
    if (!match?.[1]) return null;
    hashLine = parsePositiveInt(match[1]);
    if (hashLine === undefined) return null;
    if (match[2]) {
      hashEndLine = parsePositiveInt(match[2]);
      if (hashEndLine === undefined || hashEndLine < hashLine) return null;
    }
  }

  const colonParsed = parseColonLineSuffix(beforeHash);
  if (!colonParsed) return null;
  if (hash !== undefined && colonParsed.line !== undefined) return null;

  const line = colonParsed.line ?? hashLine;
  const endLine = colonParsed.endLine ?? hashEndLine;
  return {
    corePath: colonParsed.corePath,
    ...(line !== undefined ? { line } : {}),
    ...(endLine !== undefined ? { endLine } : {}),
  };
}

/**
 * Whether a single-segment string is a bare filename with an explicit `:line`,
 * `:line:col`, or `:line-end` suffix (e.g. `main.blood:42`, `README.md:10-24`,
 * `Makefile:12`), so URL-scheme checks do not confuse it with an unsupported scheme.
 * Never matches real schemes like `tel:1`, `javascript:1`, or `file:///...`.
 */
export function isBareFilenameWithLine(value: string): boolean {
  if (!value || value.includes('/') || value.includes('#') || value.includes('?')) {
    return false;
  }
  const parsed = parseColonLineSuffix(value);
  if (!parsed || parsed.line === undefined) return false;
  return isFileNameCandidate(parsed.corePath, true);
}

function isValidRelativeFileCore(corePath: string): boolean {
  if (!corePath || corePath.startsWith('/') || corePath.endsWith('/')) return false;
  const segments = corePath.split('/');
  if (segments.length === 0) return false;
  const last = segments[segments.length - 1] ?? '';
  if (!isFileNameCandidate(last, segments.length === 1)) return false;
  if (segments.length > 1 && (segments[0] ?? '').toLowerCase().startsWith('www.')) {
    return false;
  }
  for (let i = 0; i < segments.length - 1; i += 1) {
    const seg = segments[i] ?? '';
    if (!seg || !PATH_SEGMENT_RE.test(seg)) return false;
  }
  return true;
}

function isValidAbsoluteFileCore(corePath: string): boolean {
  if (!corePath.startsWith('/') || corePath.startsWith('//') || corePath.endsWith('/')) {
    return false;
  }
  if (isExcludedServerHttpPath(corePath)) return false;
  const segments = corePath.slice(1).split('/');
  if (segments.length < 2) return false;
  return segments.every((seg) => seg.length > 0 && seg !== '.' && seg !== '..' && PATH_SEGMENT_RE.test(seg));
}

/**
 * Parse a complete string as a recognized local/server file path with an
 * optional `:line`, `:line:col`, `:line-end`, `#Lline`, or `#Lline-Lend` suffix.
 */
export function parseFilePathTarget(value: string): ParsedFilePathTarget | null {
  const split = splitPathAndAnchor(value);
  if (!split) return null;
  const { corePath, line, endLine } = split;
  const valid = corePath.startsWith('/')
    ? isValidAbsoluteFileCore(corePath)
    : isValidRelativeFileCore(corePath);
  if (!valid) return null;
  return {
    filePath: corePath,
    ...(line !== undefined ? { line } : {}),
    ...(endLine !== undefined ? { endLine } : {}),
  };
}

/**
 * Whether a complete string has one of the local-path shapes recognized in
 * conversation prose or explicit Markdown links (including optional line/range suffix).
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
 * Resolve a Markdown document-relative link (e.g. `main.blood`, `./notes.md`,
 * `../../other-repo/specs/bedrock/bedrock.allium#L1788`) against the directory
 * of the currently viewed file.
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
    || (/^[a-z][a-z0-9+.-]*:/i.test(relativeHref) && !isBareFilenameWithLine(relativeHref))
  ) {
    return null;
  }
  const split = splitPathAndAnchor(relativeHref);
  if (!split || !isValidRelativeFileCore(split.corePath)) return null;
  const lastSlash = baseFilePath.lastIndexOf('/');
  const baseDir = lastSlash > 0 ? baseFilePath.slice(0, lastSlash) : '/';
  const resolved = normalizePosixPath(`${baseDir}/${split.corePath}`);
  if (isExcludedServerHttpPath(resolved)) return null;
  return {
    filePath: resolved,
    ...(split.line !== undefined ? { line: split.line } : {}),
    ...(split.endLine !== undefined ? { endLine: split.endLine } : {}),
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
