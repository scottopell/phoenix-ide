import { createElement } from 'react';
import type { Nodes, Root } from 'mdast';
import type { Plugin } from 'unified';
import { transcriptReferenceHref } from '../transcriptReference';
import { defaultUrlTransform, type Components } from 'react-markdown';
import { ConversationMarkdownAnchor, ConversationMarkdownImage } from './conversationMarkdown';
import { extractUnsupportedScheme } from '../utils/conversationLinks';
import { encodedPreviewUrlForAbsolutePath, isBareFilenameWithLine, resolveFilePathAgainstRoot } from '../utils/filePathTarget';

const SAFE_DATA_IMAGE = /^data:image\/(?:png|jpe?g|gif|webp|bmp|avif);base64,/i;
const BROWSER_SCREENSHOT_ATTACHMENT = /^attachment:\/\/\/(tmp\/phoenix-screenshot-[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.png)$/i;
const CONVERSATION_UUID_REF = /^@conv:([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i;
const ALLOWED_EXTERNAL_PROTOCOL = /^(?:https?|mailto)$/i;

function browserScreenshotPreviewUrl(src: string): string | undefined {
  const match = BROWSER_SCREENSHOT_ATTACHMENT.exec(src);
  return match?.[1] ? `/preview/${match[1]}` : undefined;
}

function conversationMarkdownUrlTransform(url: string, key: string): string | null | undefined {
  const trimmed = url.trim();
  if (key === 'src' && (
    /^blob:/i.test(trimmed)
    || SAFE_DATA_IMAGE.test(trimmed)
    || browserScreenshotPreviewUrl(trimmed)
  )) {
    return trimmed;
  }
  if (key === 'href') {
    const conversation = CONVERSATION_UUID_REF.exec(trimmed);
    if (conversation) return `/c/${conversation[1]}`;
    if (isBareFilenameWithLine(trimmed)) return trimmed;
    const colon = trimmed.indexOf(':');
    if (colon !== -1) {
      const firstDelimiter = trimmed.search(/[/?#]/);
      if (firstDelimiter === -1 || colon < firstDelimiter) {
        const protocol = trimmed.slice(0, colon);
        if (!ALLOWED_EXTERNAL_PROTOCOL.test(protocol)) {
          return '';
        }
      }
    }
  }
  return defaultUrlTransform(url);
}

function annotateUnsupportedScheme<T extends Nodes>(node: T, rawUrl: string): T {
  if (CONVERSATION_UUID_REF.test(rawUrl.trim())) return node;
  const scheme = extractUnsupportedScheme(rawUrl);
  if (!scheme) return node;
  const existingData = (node as { data?: { hProperties?: Record<string, unknown> } }).data;
  return {
    ...node,
    data: {
      ...existingData,
      hProperties: {
        ...existingData?.hProperties,
        'data-unsupported-scheme': scheme,
      },
    },
  };
}

export const remarkConversationTranscriptLinks: Plugin<[], Root> = () => (tree) => {
  const definitions = new Map<string, Extract<Nodes, { type: 'definition' }>>();
  function collect(node: Nodes) {
    if (node.type === 'definition' && !definitions.has(node.identifier.toUpperCase())) {
      definitions.set(node.identifier.toUpperCase(), node);
    }
    if ('children' in node) node.children.forEach(collect);
  }
  collect(tree);
  function rewrite(node: Nodes): Nodes {
    if (node.type === 'linkReference') {
      const definition = definitions.get(node.identifier.toUpperCase());
      if (definition) {
        const href = transcriptReferenceHref(definition.url);
        if (href) {
          return { type: 'link', children: node.children, url: href, title: definition.title, position: node.position };
        }
        const scheme = !CONVERSATION_UUID_REF.test(definition.url.trim())
          ? extractUnsupportedScheme(definition.url)
          : null;
        if (scheme) {
          return annotateUnsupportedScheme(
            { type: 'link', children: node.children, url: definition.url, title: definition.title, position: node.position },
            definition.url,
          );
        }
      }
    }
    if (node.type === 'link') {
      const href = transcriptReferenceHref(node.url);
      if (href) return { ...node, url: href };
      return annotateUnsupportedScheme(node, node.url);
    }
    return 'children' in node ? { ...node, children: node.children.map(rewrite) } as Nodes : node;
  }
  return rewrite(tree) as Root;
};

export function resolveConversationMarkdownImageSrc(
  src: string | undefined,
  rootDir?: string,
  baseFilePath?: string,
): string | undefined {
  if (!src) return src;
  const trimmed = src.trim();
  if (!trimmed) return undefined;

  const screenshotPreview = browserScreenshotPreviewUrl(trimmed);
  if (screenshotPreview) return screenshotPreview;

  if (/^(?:https?:|blob:)/i.test(trimmed) || trimmed.startsWith('//') || SAFE_DATA_IMAGE.test(trimmed)) {
    return trimmed;
  }

  if (/^[a-z][a-z0-9+.-]*:/i.test(trimmed)) {
    return undefined;
  }

  const [, path, query = '', fragment = ''] = /^([^?#]*)(\?[^#]*)?(#.*)?$/s.exec(trimmed) ?? [];
  if (!path) return undefined;
  if (path === '/preview' || path.startsWith('/preview/')) return trimmed;

  // Preview's reserved cwd parameter expands its search roots. Don't turn an
  // ordinary Markdown file URL's query into a request for that extra access.
  const parameters = new URLSearchParams(query);
  let previewQuery = query;
  if (parameters.has('cwd')) {
    parameters.delete('cwd');
    previewQuery = parameters.size > 0 ? `?${parameters}` : '';
  }
  const suffix = previewQuery + fragment;

  if (path.startsWith('/')) {
    return rootDir ? encodedPreviewUrlForAbsolutePath(path) + suffix : undefined;
  }

  const baseDir = baseFilePath?.startsWith('/')
    ? baseFilePath.slice(0, baseFilePath.lastIndexOf('/') + 1)
    : rootDir;
  if (!baseDir) return undefined;
  return encodedPreviewUrlForAbsolutePath(resolveFilePathAgainstRoot(path, baseDir.replaceAll('%', '%25'))) + suffix;
}

export interface ConversationMarkdownContext {
  rootDir?: string | undefined;
  baseFilePath?: string | undefined;
  onFileClick?: ((filePath: string, line?: number, endLine?: number) => void) | undefined;
  onHashClick?: ((hash: string) => void) | undefined;
}

export function createConversationMarkdownComponents(ctx: ConversationMarkdownContext = {}): Components {
  return {
    a: (props) => createElement(ConversationMarkdownAnchor, {
      ...props,
      onFileClick: ctx.onFileClick,
      filePathCopyContext: ctx.rootDir ? { rootDir: ctx.rootDir } : undefined,
      baseFilePath: ctx.baseFilePath,
      onHashClick: ctx.onHashClick,
    }),
    img: ({ src, ...props }) => createElement(ConversationMarkdownImage, {
      ...props,
      src: resolveConversationMarkdownImageSrc(src, ctx.rootDir, ctx.baseFilePath),
    }),
  } satisfies Components;
}

export const CONVERSATION_MARKDOWN_COMPONENTS: Components = createConversationMarkdownComponents();

export const CONVERSATION_MARKDOWN_URL_TRANSFORM = conversationMarkdownUrlTransform;