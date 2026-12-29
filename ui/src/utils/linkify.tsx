/* eslint-disable react-refresh/only-export-components */
/**
 * Text linkification utility
 *
 * Parses text to find URLs and file paths, rendering them as clickable elements.
 * File paths open in the prose reader when clicked; same-origin Phoenix routes
 * navigate in-app when rendered inside the router.
 */

import React from 'react';
import { FilePathLink } from './FilePathLink';
import { BareUrlLink } from './BareUrlLink';
import {
  FILE_PATH_REGEX,
  isConversationFilePath,
  parseFilePathTarget,
  type ParsedFilePathTarget,
} from './filePathTarget';

export { isConversationFilePath, parseFilePathTarget, type ParsedFilePathTarget };

// Regex for matching URLs (http:// and https://)
// Avoids matching trailing punctuation that's likely not part of the URL
// eslint-disable-next-line no-useless-escape
const URL_REGEX = /https?:\/\/[^\s<>"'`\]\)]+[^\s<>"'`\]\).,:;!?]/g;

export interface LinkifySegment {
  type: 'text' | 'link' | 'file';
  content: string;
  href: string | undefined;
  filePath: string | undefined;
  line?: number | undefined;
  endLine?: number | undefined;
}

interface MatchInfo {
  index: number;
  length: number;
  type: 'link' | 'file';
  content: string;
  href?: string;
  filePath?: string;
  line?: number | undefined;
  endLine?: number | undefined;
}

/**
 * Parse text and extract URLs and file paths as separate segments.
 */
export function parseLinks(text: string): LinkifySegment[] {
  const matches: MatchInfo[] = [];

  // Find all URL matches
  URL_REGEX.lastIndex = 0;
  let match;
  while ((match = URL_REGEX.exec(text)) !== null) {
    matches.push({
      index: match.index,
      length: match[0].length,
      type: 'link',
      content: match[0],
      href: match[0],
    });
  }

  // Find all file path matches
  FILE_PATH_REGEX.lastIndex = 0;
  while ((match = FILE_PATH_REGEX.exec(text)) !== null) {
    // Skip if this overlaps with a URL match
    const overlaps = matches.some(
      (m) => match!.index < m.index + m.length && match!.index + match![0].length > m.index,
    );
    if (!overlaps) {
      const parsed = parseFilePathTarget(match[0]);
      if (parsed) {
        matches.push({
          index: match.index,
          length: match[0].length,
          type: 'file',
          content: match[0],
          filePath: parsed.filePath,
          line: parsed.line,
          endLine: parsed.endLine,
        });
      }
    }
  }

  // Sort matches by index
  const sortedMatches = matches.toSorted((a, b) => a.index - b.index);

  // Build results
  const results: LinkifySegment[] = [];
  let lastIndex = 0;

  for (const m of sortedMatches) {
    // Add text before the match
    if (m.index > lastIndex) {
      results.push({
        type: 'text',
        content: text.slice(lastIndex, m.index),
        href: undefined,
        filePath: undefined,
      });
    }

    // Add the match
    if (m.type === 'link') {
      results.push({
        type: 'link',
        content: m.content,
        href: m.href,
        filePath: undefined,
      });
    } else {
      results.push({
        type: 'file',
        content: m.content,
        href: undefined,
        filePath: m.filePath,
        ...(m.line !== undefined ? { line: m.line } : {}),
        ...(m.endLine !== undefined ? { endLine: m.endLine } : {}),
      });
    }

    lastIndex = m.index + m.length;
  }

  // Add remaining text after last match
  if (lastIndex < text.length) {
    results.push({
      type: 'text',
      content: text.slice(lastIndex),
      href: undefined,
      filePath: undefined,
    });
  }

  return results;
}

export interface FilePathCopyContext {
  rootDir: string;
}

/**
 * Convert text containing URLs and file paths into React elements.
 * Same-origin Phoenix URLs navigate in-app; external URLs open in new tabs;
 * file paths render as clickable spans that trigger `onFileClick`.
 */
export function linkifyText(
  text: string,
  onFileClick?: (filePath: string, line?: number, endLine?: number) => void,
  filePathCopyContext?: FilePathCopyContext,
): React.ReactNode {
  const segments = parseLinks(text);

  if (segments.length === 0) {
    return text;
  }

  // If there's only one text segment with no links, return plain text
  if (segments.length === 1 && segments[0]?.type === 'text') {
    return text;
  }

  return segments.map((segment, index) => {
    if (segment.type === 'link' && segment.href) {
      return <BareUrlLink key={index} href={segment.href} content={segment.content} />;
    }
    if (segment.type === 'file') {
      return (
        <FilePathLink
          key={index}
          filePath={segment.filePath!}
          line={segment.line}
          endLine={segment.endLine}
          onFileClick={onFileClick}
          filePathCopyContext={filePathCopyContext}
        >
          {segment.content}
        </FilePathLink>
      );
    }
    return <React.Fragment key={index}>{segment.content}</React.Fragment>;
  });
}