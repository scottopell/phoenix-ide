import { mathSource } from './markdownMathSyntax';
import type { Nodes } from 'mdast';
import type {} from './markdown-disclosures/types';
import { prepareMarkdown } from './prepareMarkdown';
import { safePrefix } from '../utils/textBounds';

/** Navigation surfaces show at most 200 characters; the slack absorbs syntax
 *  such as link destinations. Bounds all per-chapter text work. */
export const CHAPTER_SOURCE_MAX_CHARS = 1000;
const DISCLOSURE_SOURCE_MAX_CHARS = 50_000;

const MAY_CONTAIN_MARKDOWN = /[\\`*_[\]<>~|&]|^[ \t]*(?:#|[-+=]|\d+[.)])/m;

function plainText(node: Nodes): string {
  switch (node.type) {
    case 'inlineMath': return mathSource(node);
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
    case 'disclosureDetails':
      // A collapsed disclosure displays only its summary.
      return (node.data.hProperties.open ? node.children : node.children.slice(0, 1)).map(plainText).join(' ');
    case 'paragraph':
    case 'disclosureSummary':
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

/** Operator text as a navigation label. The transcript shows prompts as typed,
 *  so nothing but whitespace is changed. */
export function literalDisplayText(source: string): string {
  return safePrefix(source.trimStart(), CHAPTER_SOURCE_MAX_CHARS).replace(/\s+/g, ' ').trim();
}

/** Assistant prose as a navigation label: what the transcript displays, with
 *  Markdown syntax removed, whitespace collapsed and length bounded. Falls back
 *  to the source when nothing is left. */
export function proseDisplayText(source: string): string {
  const start = source.trimStart();
  const prefix = safePrefix(start, CHAPTER_SOURCE_MAX_CHARS);
  // A disclosure is recognized only together with its closing tag.
  const bounded = /<details/i.test(prefix) ? safePrefix(start, DISCLOSURE_SOURCE_MAX_CHARS) : prefix;
  const text = MAY_CONTAIN_MARKDOWN.test(bounded) ? plainText(prepareMarkdown(bounded, 'conversation')) : bounded;
  return literalDisplayText(text) || literalDisplayText(prefix);
}
