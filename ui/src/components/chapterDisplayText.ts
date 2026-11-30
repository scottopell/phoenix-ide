import type { Nodes } from 'mdast';
import { prepareMarkdown } from './prepareMarkdown';
import { safePrefix } from '../utils/textBounds';

/** Navigation surfaces show at most 200 characters; the slack absorbs syntax
 *  such as link destinations. Bounds all per-chapter text work. */
export const CHAPTER_SOURCE_MAX_CHARS = 1000;

const MAY_CONTAIN_MARKDOWN = /[\\`*_[\]<>~|&]|^[ \t]*(?:#|[-+=]|\d+[.)])/m;

function plainText(node: Nodes): string {
  switch (node.type) {
    case 'text':
    case 'inlineCode':
    case 'code':
    case 'html':
      return node.value;
    case 'image':
    case 'imageReference':
      return node.alt ?? '';
    case 'break':
    case 'thematicBreak':
    case 'definition':
      return ' ';
    case 'list':
      // Ordinals are kept: "2. Go ahead" is how a reader recognizes the item.
      return node.children.map((item, index) =>
        `${node.ordered ? `${(node.start ?? 1) + index}. ` : ''}${plainText(item)}`).join(' ');
    case 'paragraph':
    case 'heading':
    case 'emphasis':
    case 'strong':
    case 'delete':
    case 'link':
    case 'linkReference':
      return node.children.map(plainText).join('');
    default:
      return 'children' in node ? node.children.map(plainText).join(' ') : '';
  }
}

/** Chapter text as a navigation label: bounded, Markdown syntax removed,
 *  whitespace collapsed. Falls back to the source when nothing is left. */
export function chapterDisplayText(source: string): string {
  const bounded = safePrefix(source.trimStart(), CHAPTER_SOURCE_MAX_CHARS);
  const text = MAY_CONTAIN_MARKDOWN.test(bounded) ? plainText(prepareMarkdown(bounded, 'standard')) : bounded;
  const collapsed = text.replace(/\s+/g, ' ').trim();
  return collapsed || bounded.replace(/\s+/g, ' ').trim();
}
