import { isBareFilenameWithLine, parseFilePathTarget, resolveRelativeDocumentPath } from './filePathTarget';

export type ConversationLinkClassification =
  | {
      kind: 'app_route';
      to: string;
      fullReload: boolean;
    }
  | {
      kind: 'same_conversation_message';
      hash: string;
    }
  | {
      kind: 'footnote_anchor';
      hash: string;
    }
  | {
      kind: 'viewer_heading';
      hash: string;
    }
  | {
      kind: 'file_path';
      filePath: string;
      line?: number | undefined;
      endLine?: number | undefined;
    }
  | {
      kind: 'external';
      href: string;
      protocol: 'http:' | 'https:' | 'mailto:' | 'protocol_relative';
    }
  | {
      kind: 'unsupported';
      scheme?: string | undefined;
      reason: string;
    };

export interface ClassifyConversationLinkOptions {
  currentOrigin?: string | undefined;
  currentPathname?: string | undefined;
  baseFilePath?: string | undefined;
  allowViewerHeading?: boolean | undefined;
  unsupportedSchemeHint?: string | undefined;
}

const PHOENIX_CONVERSATION_ROUTE_RE =
  /^\/(?:(?:c|product-conversations|chains)\/[^/]+|transcript|global(?:\/[^/]+)?)\/?$/;

// Exact non-conversation SPA routes aligned with `crates/phoenix-ide/src/api/spa_routes.rs`
// plus public share routes (`/s/:token`).
const PHOENIX_NON_CONVERSATION_SPA_ROUTE_RE =
  /^\/(?:(?:new|terminal|about|usage|codex\/login|settings\/(?:llm-language|slack|mcp)|s\/[^/]+)\/?)?$/;

const SAME_CONVERSATION_MESSAGE_HASH_RE = /^#message-[^\s#]+$/u;
const GFM_FOOTNOTE_HASH_RE = /^#user-content-(?:md-[a-z0-9_-]+-)?fn(?:ref)?-[^\s#]+$/u;

// eslint-disable-next-line no-control-regex -- rejecting control and hidden characters is intentional
const CONTROL_OR_HIDDEN_CHAR_RE = /[\u0000-\u001f\u007f\u00ad\u061c\u180e\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufdd0-\ufdef\ufeff]/;

const EXPLICIT_SCHEME_RE = /^([a-z][a-z0-9+.-]*):/i;
const SAFE_EXTERNAL_SCHEME_RE = /^(?:https?|mailto)$/i;

export function isPhoenixConversationRoute(path: string): boolean {
  return PHOENIX_CONVERSATION_ROUTE_RE.test(path);
}

export function isPhoenixSpaRoute(path: string): boolean {
  return isPhoenixConversationRoute(path) || PHOENIX_NON_CONVERSATION_SPA_ROUTE_RE.test(path);
}

/**
 * Extract a safe ASCII label for an unsupported URL scheme or malformed typed
 * reference (`@conv:`, `@transcript:`), without echoing any untrusted payload.
 */
export function extractUnsupportedScheme(rawUrl: string): string | null {
  const trimmed = rawUrl.trim();
  if (!trimmed) return null;
  if (/^@conv:/i.test(trimmed)) return 'conv';
  if (/^@transcript:/i.test(trimmed)) return 'transcript';
  if (isBareFilenameWithLine(trimmed)) return null;
  const match = EXPLICIT_SCHEME_RE.exec(trimmed);
  if (!match?.[1]) return null;
  const scheme = match[1].toLowerCase();
  if (SAFE_EXTERNAL_SCHEME_RE.test(scheme)) return null;
  return scheme;
}

export function unsupportedLinkReason(scheme?: string | undefined): string {
  switch (scheme) {
    case 'file':
      return 'Unsupported link: file:// URLs cannot open in Phoenix (use a workspace or server file path instead).';
    case 'credentials':
      return 'Unsupported link: URLs containing embedded credentials are blocked.';
    case 'conv':
    case 'transcript':
      return `Unsupported link: malformed @${scheme}: citation.`;
    default:
      return scheme
        ? `Unsupported link: ${scheme}: URLs cannot open in Phoenix.`
        : 'Unsupported link destination.';
  }
}

function normalizeRouteDestination(pathname: string, search: string, hash: string): string {
  const cleanPath = pathname === '/' ? '/' : pathname.replace(/\/$/, '');
  return `${cleanPath}${search}${hash}`;
}

export function appLocalDestination(
  href: string | undefined,
  currentOrigin?: string | undefined,
): string | undefined {
  if (!href) return undefined;
  const origin = currentOrigin ?? (typeof window !== 'undefined' ? window.location.origin : undefined);
  if (!origin) return undefined;
  if (href.startsWith('//')) return undefined;
  if (!href.startsWith('/') && !EXPLICIT_SCHEME_RE.test(href)) return undefined;
  try {
    const destination = new URL(href, origin);
    if (destination.username || destination.password) return undefined;
    if (destination.origin !== origin) return undefined;
    if (!isPhoenixSpaRoute(destination.pathname)) return undefined;
    return normalizeRouteDestination(destination.pathname, destination.search, destination.hash);
  } catch {
    return undefined;
  }
}

export function classifyConversationLink(
  href: string | undefined,
  options: ClassifyConversationLinkOptions = {},
): ConversationLinkClassification {
  const hint = options.unsupportedSchemeHint?.toLowerCase();
  const trimmed = href?.trim() ?? '';
  if (!trimmed) {
    return {
      kind: 'unsupported',
      ...(hint ? { scheme: hint } : {}),
      reason: unsupportedLinkReason(hint),
    };
  }
  if (CONTROL_OR_HIDDEN_CHAR_RE.test(trimmed)) {
    return {
      kind: 'unsupported',
      ...(hint ? { scheme: hint } : {}),
      reason: unsupportedLinkReason(hint),
    };
  }

  // Reject unsupported explicit schemes before any URL/path fallback.
  const unsupportedScheme = extractUnsupportedScheme(trimmed);
  if (unsupportedScheme) {
    return {
      kind: 'unsupported',
      scheme: unsupportedScheme,
      reason: unsupportedLinkReason(unsupportedScheme),
    };
  }

  // Step 1: Same-origin Phoenix SPA routes take precedence over local file detection.
  const appDestination = appLocalDestination(trimmed, options.currentOrigin);
  if (appDestination) {
    const onShareRoute = options.currentPathname?.startsWith('/s/') ?? false;
    const targetIsShareRoute = appDestination === '/s' || appDestination.startsWith('/s/');
    return {
      kind: 'app_route',
      to: appDestination,
      fullReload: onShareRoute && !targetIsShareRoute,
    };
  }

  // Step 2: Same-page fragments (never open in a new tab / popup).
  if (trimmed.startsWith('#')) {
    if (GFM_FOOTNOTE_HASH_RE.test(trimmed)) {
      return { kind: 'footnote_anchor', hash: trimmed };
    }
    if (!options.baseFilePath && SAME_CONVERSATION_MESSAGE_HASH_RE.test(trimmed)) {
      return { kind: 'same_conversation_message', hash: trimmed };
    }
    if (options.allowViewerHeading && trimmed.length > 1) {
      return { kind: 'viewer_heading', hash: trimmed };
    }
    return {
      kind: 'unsupported',
      reason: 'Unsupported in-message fragment link.',
    };
  }

  // Step 3: Local/server/worktree file paths (including viewed-file-relative links in FileViewer).
  if (
    options.baseFilePath
    && !trimmed.startsWith('/')
    && !trimmed.startsWith('?')
    && (!EXPLICIT_SCHEME_RE.test(trimmed) || isBareFilenameWithLine(trimmed))
  ) {
    const docRelative = resolveRelativeDocumentPath(options.baseFilePath, trimmed);
    if (docRelative) {
      return { kind: 'file_path', ...docRelative };
    }
    return {
      kind: 'unsupported',
      ...(hint ? { scheme: hint } : {}),
      reason: unsupportedLinkReason(hint),
    };
  }
  const fileTarget = parseFilePathTarget(trimmed);
  if (fileTarget) {
    return { kind: 'file_path', ...fileTarget };
  }

  // Step 4: Safe external browser URLs (credential-free http/https, mailto, protocol-relative).
  if (/^mailto:/i.test(trimmed)) {
    const remainder = trimmed.slice('mailto:'.length).trim();
    if (!remainder || /\s/.test(remainder)) {
      return { kind: 'unsupported', scheme: 'mailto', reason: unsupportedLinkReason('mailto') };
    }
    return { kind: 'external', href: trimmed, protocol: 'mailto:' };
  }

  if (trimmed.startsWith('//')) {
    const origin = options.currentOrigin ?? (typeof window !== 'undefined' ? window.location.origin : 'https://phoenix.invalid');
    try {
      const parsed = new URL(trimmed, origin);
      if ((parsed.protocol !== 'http:' && parsed.protocol !== 'https:') || !parsed.host) {
        return { kind: 'unsupported', reason: unsupportedLinkReason() };
      }
      if (parsed.username || parsed.password) {
        return { kind: 'unsupported', scheme: 'credentials', reason: unsupportedLinkReason('credentials') };
      }
      return { kind: 'external', href: trimmed, protocol: 'protocol_relative' };
    } catch {
      return { kind: 'unsupported', reason: unsupportedLinkReason() };
    }
  }

  if (/^https?:/i.test(trimmed)) {
    try {
      const parsed = new URL(trimmed);
      if ((parsed.protocol !== 'http:' && parsed.protocol !== 'https:') || !parsed.host) {
        return { kind: 'unsupported', reason: unsupportedLinkReason() };
      }
      if (parsed.username || parsed.password) {
        return { kind: 'unsupported', scheme: 'credentials', reason: unsupportedLinkReason('credentials') };
      }
      return { kind: 'external', href: trimmed, protocol: parsed.protocol };
    } catch {
      return { kind: 'unsupported', reason: unsupportedLinkReason() };
    }
  }

  return {
    kind: 'unsupported',
    ...(hint ? { scheme: hint } : {}),
    reason: unsupportedLinkReason(hint),
  };
}
