import React from 'react';
import { Link, useInRouterContext, useLocation } from 'react-router-dom';
import { FilePathLink } from '../utils/FilePathLink';
import { type FilePathCopyContext } from '../utils/linkify';
import { classifyConversationLink } from '../utils/conversationLinks';
import { coordinatorConversationLinkState } from './conversationReturnOrigin';
import './conversationMarkdown.css';

const INLINE_LINK_CLASS = 'conversation-markdown-link';
const UNSUPPORTED_LINK_CLASS = 'conversation-markdown-unsupported-link';

export type MarkdownAnchorProps = React.ComponentPropsWithoutRef<'a'> & {
  node?: unknown;
  onFileClick?: ((filePath: string, line?: number, endLine?: number) => void) | undefined;
  filePathCopyContext?: FilePathCopyContext | undefined;
  baseFilePath?: string | undefined;
  onHashClick?: ((hash: string) => void) | undefined;
  'data-unsupported-scheme'?: string | undefined;
};
export type MarkdownImageProps = React.ComponentPropsWithoutRef<'img'> & { node?: unknown };

function renderClassifiedAnchor(
  props: MarkdownAnchorProps,
  location: { pathname: string; search: string; hash: string; state?: unknown } | null,
) {
  const {
    node,
    children,
    href,
    onFileClick,
    filePathCopyContext,
    baseFilePath,
    onHashClick,
    'data-unsupported-scheme': unsupportedSchemeHint,
    ...rest
  } = props;
  void node;

  const classified = classifyConversationLink(href, {
    currentPathname: location?.pathname,
    baseFilePath,
    allowViewerHeading: onHashClick !== undefined,
    unsupportedSchemeHint,
  });

  switch (classified.kind) {
    case 'app_route': {
      const className = [rest.className, INLINE_LINK_CLASS].filter(Boolean).join(' ');
      if (classified.fullReload || !location) {
        return (
          <a {...rest} className={className} href={classified.to}>
            {children}
          </a>
        );
      }
      return (
        <Link
          {...rest}
          to={classified.to}
          className={className}
          state={coordinatorConversationLinkState(
            `${location.pathname}${location.search}${location.hash}`,
            classified.to,
          )}
        >
          {children}
        </Link>
      );
    }

    case 'same_conversation_message': {
      const className = [rest.className, INLINE_LINK_CLASS].filter(Boolean).join(' ');
      if (!location) {
        return (
          <a {...rest} className={className} href={classified.hash}>
            {children}
          </a>
        );
      }
      return (
        <Link
          {...rest}
          to={`${location.pathname}${location.search}${classified.hash}`}
          state={location.state}
          className={className}
        >
          {children}
        </Link>
      );
    }

    case 'footnote_anchor':
      return (
        <a {...rest} className={[rest.className, INLINE_LINK_CLASS].filter(Boolean).join(' ')} href={classified.hash}>
          {children}
        </a>
      );

    case 'viewer_heading': {
      const className = [rest.className, INLINE_LINK_CLASS].filter(Boolean).join(' ');
      return (
        <a
          {...rest}
          className={className}
          href={classified.hash}
          onClick={(event) => {
            rest.onClick?.(event);
            if (!event.defaultPrevented && onHashClick) {
              event.preventDefault();
              onHashClick(classified.hash);
            }
          }}
        >
          {children}
        </a>
      );
    }

    case 'file_path':
      return (
        <FilePathLink
          filePath={classified.filePath}
          line={classified.line}
          endLine={classified.endLine}
          onFileClick={onFileClick}
          filePathCopyContext={filePathCopyContext}
        >
          {children}
        </FilePathLink>
      );

    case 'external':
      return (
        <a
          {...rest}
          className={[rest.className, INLINE_LINK_CLASS].filter(Boolean).join(' ')}
          href={classified.href}
          target="_blank"
          rel="noopener noreferrer"
        >
          {children}
        </a>
      );

    case 'unsupported':
      return (
        <span
          className={[rest.className, UNSUPPORTED_LINK_CLASS].filter(Boolean).join(' ')}
          data-unsupported-link="true"
          {...(classified.scheme ? { 'data-unsupported-scheme': classified.scheme } : {})}
          title={classified.reason}
        >
          {children}
        </span>
      );
  }
}

function RouterConversationMarkdownAnchor(props: MarkdownAnchorProps) {
  const location = useLocation();
  return renderClassifiedAnchor(props, location);
}

export function ConversationMarkdownAnchor(props: MarkdownAnchorProps) {
  const inRouter = useInRouterContext();
  if (inRouter) {
    return <RouterConversationMarkdownAnchor {...props} />;
  }
  return renderClassifiedAnchor(props, null);
}

export function ConversationMarkdownImage({ node, ...props }: MarkdownImageProps) {
  void node;
  return <MarkdownImage key={props.src} {...props} />;
}

function MarkdownImage({ src, alt, onError, ...props }: React.ComponentPropsWithoutRef<'img'>) {
  const [failed, setFailed] = React.useState(false);
  if (!src || failed) {
    const label = alt?.trim();
    return (
      <span className={props.className} title={props.title}>
        {label ? `Image unavailable: ${label}.` : 'Image unavailable.'}
        {src?.startsWith('/preview/') ? ' Check that the file exists in a folder Phoenix can preview.' : ''}
      </span>
    );
  }
  return (
    <img
      {...props}
      className={[props.className, 'conversation-markdown-image'].filter(Boolean).join(' ')}
      src={src}
      alt={alt ?? ''}
      loading="lazy"
      decoding="async"
      onError={(event) => {
        setFailed(true);
        onError?.(event);
      }}
    />
  );
}