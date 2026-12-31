import { mathSource } from './components/markdownMathSyntax';
import type { Nodes, PhrasingContent, Root, RootContent } from 'mdast';
import { prepareMarkdown } from './components/prepareMarkdown';

/** Neutral form of the conversation renderer's output, shared with the native
 * Markdown crate's tests (crates/phoenix-markdown/tests/parity.json). */
export interface ParityText {
  text: string;
  /** [start, end, styles, target]: UTF-16 range; styles from "bics" (strong,
   * emphasis, code, strikethrough); target is a URL, "note:N", or null. */
  spans: [number, number, string, string | null][];
}
export type ParityBlock =
  | { kind: 'paragraph'; content: ParityText }
  | { kind: 'heading'; level: number; content: ParityText }
  | { kind: 'code'; language: string | null; text: string }
  | { kind: 'quote'; blocks: ParityBlock[] }
  | { kind: 'list'; start: number | null; items: { task: boolean | null; blocks: ParityBlock[] }[] }
  | { kind: 'table'; align: (string | null)[]; rows: ParityText[][] }
  | { kind: 'rule' }
  | { kind: 'source'; text: string }
  | { kind: 'footnotes'; notes: { number: number; blocks: ParityBlock[] }[] }
  | { kind: 'details'; open: boolean; summary: ParityText; blocks: ParityBlock[] };

const newlines = (text: string) => text.replace(/\r\n?/g, '\n');

function footnoteNumbers(tree: Root) {
  const definitions = new Map<string, Extract<Nodes, { type: 'footnoteDefinition' }>>();
  const body: string[] = [];
  const inNote = new Map<string, string[]>();
  (function walk(node: Nodes, note: string | null) {
    if (node.type === 'footnoteDefinition') {
      // A repeated definition is not shown, and nothing reaches what it refers to.
      const first = !definitions.has(node.identifier);
      if (first) definitions.set(node.identifier, node);
      note = first ? node.identifier : '';
    }
    if (node.type === 'footnoteReference') {
      const list = note === null ? body : inNote.get(note) ?? [];
      list.push(node.identifier);
      if (note !== null) inNote.set(note, list);
    }
    if ('children' in node) for (const child of node.children) walk(child, note);
  })(tree, null);
  const numbers = new Map<string, number>();
  const queue = [...body];
  for (let id = queue.shift(); id !== undefined; id = queue.shift()) {
    if (numbers.has(id) || !definitions.has(id)) continue;
    numbers.set(id, numbers.size + 1);
    queue.push(...inNote.get(id) ?? []);
  }
  return { numbers, definitions };
}

export function parityBlocks(source: string): ParityBlock[] {
  const tree = prepareMarkdown(source, 'conversation');
  const { numbers, definitions } = footnoteNumbers(tree);

  function phrasing(nodes: PhrasingContent[]): ParityText {
    const result: ParityText = { text: '', spans: [] };
    const add = (text: string, styles: ReadonlySet<string>, target: string | null) => {
      const start = result.text.length;
      result.text += text;
      const style = [...styles].toSorted().join('');
      if (!text || (!style && target === null)) return;
      const last = result.spans.at(-1);
      if (last && last[1] === start && last[2] === style && last[3] === target) last[1] = result.text.length;
      else result.spans.push([start, result.text.length, style, target]);
    };
    (function walk(children: PhrasingContent[], styles: ReadonlySet<string>, target: string | null) {
      const styled = (style: string) => new Set([...styles, style]);
      for (const node of children) {
        switch (node.type) {
          case 'text': add(newlines(node.value).replace(/\n/g, ' '), styles, target); break;
          case 'inlineMath': add(mathSource(node), styles, target); break;
          case 'inlineCode': add(newlines(node.value).replace(/\n/g, ' '), styled('c'), target); break;
          case 'html': add(newlines(node.value), styles, target); break;
          case 'break': add('\n', styles, target); break;
          case 'strong': walk(node.children, styled('b'), target); break;
          case 'emphasis': walk(node.children, styled('i'), target); break;
          case 'delete': walk(node.children, styled('s'), target); break;
          case 'link': walk(node.children, styles, node.url); break;
          case 'image': add(newlines(node.alt ?? '').replace(/\n/g, ' ') || 'Image', new Set(), target ?? node.url); break;
          case 'footnoteReference': {
            const number = numbers.get(node.identifier);
            add(number === undefined ? `[^${node.label ?? node.identifier}]` : String(number), new Set(), number === undefined ? target : `note:${number}`);
            break;
          }
          default: throw new Error(`Unresolved phrasing: ${node.type}`);
        }
      }
    })(nodes, new Set(), null);
    return result;
  }

  function blocks(nodes: RootContent[]): ParityBlock[] {
    return nodes.flatMap((node): ParityBlock[] => {
      switch (node.type) {
        case 'paragraph': return [{ kind: 'paragraph', content: phrasing(node.children) }];
        case 'heading': return [{ kind: 'heading', level: node.depth, content: phrasing(node.children) }];
        case 'code': return [{ kind: 'code', language: node.lang ?? null, text: newlines(node.value) }];
        case 'blockquote': return [{ kind: 'quote', blocks: blocks(node.children) }];
        case 'list': return [{
          kind: 'list', start: node.ordered ? node.start ?? 1 : null,
          items: node.children.map(item => ({ task: item.checked ?? null, blocks: blocks(item.children) })),
        }];
        case 'table': {
          const columns = node.align?.length ?? 0;
          return [{
            kind: 'table', align: (node.align ?? []).map(value => value ?? null),
            rows: node.children.map(row => Array.from({ length: columns }, (_, column) =>
              phrasing(row.children[column]?.children ?? []))),
          }];
        }
        case 'thematicBreak': return [{ kind: 'rule' }];
        case 'html': return [{ kind: 'source', text: newlines(node.value) }];
        case 'disclosureDetails': return [{
          kind: 'details', open: node.data.hProperties.open === true,
          summary: phrasing(node.children[0].children), blocks: blocks(node.children.slice(1) as RootContent[]),
        }];
        case 'definition': case 'footnoteDefinition': return [];
        default: throw new Error(`Unexpected block: ${node.type}`);
      }
    });
  }

  const result = blocks(tree.children);
  const notes = [...numbers].map(([id, number]) => ({ number, blocks: blocks(definitions.get(id)!.children) }));
  if (notes.length) result.push({ kind: 'footnotes', notes });
  return result;
}
