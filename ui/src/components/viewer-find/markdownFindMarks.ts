import { markdownMathProperties, searchableMarkdownMath } from '../markdownMathPresentation';

export type HastNode = {
  type?: string;
  value?: string;
  position?: { start?: { offset?: number }; end?: { offset?: number } };
  children?: HastNode[];
  tagName?: string;
  properties?: Record<string, unknown>;
};

interface MarkdownFindMark {
  start: number;
  end: number;
  properties: Record<string, unknown>;
}

function mark(child: HastNode, properties: Record<string, unknown>): HastNode {
  return { type: 'element', tagName: 'mark', properties, children: [child] };
}

const LIST_ITEM_BLOCKS = new Set(['ol', 'ul', 'p', 'blockquote', 'pre', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'table', 'hr']);

export function decorateMarkdownTextNodes(root: HastNode, matches: readonly MarkdownFindMark[]): void {
  let cursor = 0;
  const visit = (parent: HastNode) => {
    if (!parent.children) return;
    const nextChildren: HastNode[] = [];
    let afterHardBreak = false;
    for (const child of parent.children) {
      const math = markdownMathProperties(child.properties);
      const formula = math && searchableMarkdownMath(math.tex, math.display);
      if (formula) {
        let decorated = child;
        const end = cursor + formula.text.length;
        for (const match of matches) {
          if (match.start >= end || match.end <= cursor || end === cursor) continue;
          decorated = mark(decorated, math.display ? { ...match.properties, style: 'display:block' } : match.properties);
        }
        cursor = end;
        nextChildren.push(decorated);
      } else if (child.type === 'text' && child.value !== undefined) {
        // mdast-util-to-hast inserts a synthetic newline after a hard break.
        const value = afterHardBreak && !child.position && child.value === '\n' ? '' : child.value;
        const end = cursor + value.length;
        let emitted = 0;
        for (const match of matches) {
          const start = Math.max(match.start - cursor, emitted);
          const stop = Math.min(match.end - cursor, value.length);
          if (start >= stop) continue;
          if (start > emitted) nextChildren.push({ type: 'text', value: value.slice(emitted, start) });
          nextChildren.push(mark({ type: 'text', value: value.slice(start, stop) }, match.properties));
          emitted = stop;
        }
        if (emitted === 0) nextChildren.push(child);
        else if (emitted < value.length) nextChildren.push({ type: 'text', value: value.slice(emitted) });
        cursor = end;
      } else {
        if (child.type === 'raw') cursor += child.value?.length ?? 0;
        else if (child.tagName !== 'sup' && (parent.tagName !== 'li' || !LIST_ITEM_BLOCKS.has(child.tagName ?? ''))) visit(child);
        nextChildren.push(child);
      }
      afterHardBreak = child.tagName === 'br';
    }
    parent.children = nextChildren;
  };
  visit(root);
}
