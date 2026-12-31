import type { Nodes, Root } from 'mdast';
import remarkGfm from 'remark-gfm';
import remarkParse from 'remark-parse';
import { unified } from 'unified';
import { basicOptions, gfmOptions, interpretMarkdown, type MarkdownConfiguration } from './remarkDetails';
import { mathSyntax, mathCompiler, markDisplayMath, remarkMathSyntax } from './markdownMathSyntax';

export type MarkdownMode = 'conversation' | 'standard';
const standardBasicParser = unified().use(remarkParse);
const standardGfmParser = unified().use(remarkParse).use(remarkGfm);
const standardMathParser = unified().use(remarkParse).use(remarkMathSyntax);
const standardGfmMathParser = unified().use(remarkParse).use(remarkGfm).use(remarkMathSyntax);

function withMath(options: MarkdownConfiguration): MarkdownConfiguration {
  return {
    ...options,
    extensions: [...(options.extensions ?? []), mathSyntax],
    mdastExtensions: [...(options.mdastExtensions ?? []), mathCompiler],
  };
}

const basicMathOptions = withMath(basicOptions);
const gfmMathOptions = withMath(gfmOptions);

/** Visits each line once; the equivalent backtracking regex is quadratic in pipes. */
function pipeLineBeforeDashLine(text: string): boolean {
  for (let pipe = text.indexOf('|'); pipe !== -1;) {
    const end = text.indexOf('\n', pipe);
    if (end === -1) return false;
    const nextEnd = text.indexOf('\n', end + 1);
    if (text.slice(end + 1, nextEnd === -1 ? undefined : nextEnd).includes('-')) return true;
    pipe = text.indexOf('|', end + 1);
  }
  return false;
}

/** Cheap pre-filter so plain prose/code skips micromark-extension-gfm overhead. */
export function usesGfmSyntax(text: string): boolean {
  if (text.includes('http://') || text.includes('https://') || text.includes('www.') || text.includes('mailto:') || text.includes('xmpp:')) return true;
  if (text.includes('[^')) return true;
  if (text.includes('[') && /\[[ xX]\]/.test(text)) return true;
  if (pipeLineBeforeDashLine(text)) return true;
  if (text.includes('~') && (/(?:^|[^~])~[^\s~](?:[^\n~]*[^\s~])?~(?:[^~]|$)/.test(text) || /~~[^\n]+~~/.test(text))) return true;
  if (text.includes('@') && /[A-Za-z0-9._%+-]@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b/.test(text)) return true;
  return false;
}

export function prepareMarkdown(source: string, mode: MarkdownMode, enableMath = true): Root {
  const gfm = usesGfmSyntax(source);
  const math = enableMath && source.includes('$');
  const definitions = new Map<string, Extract<Nodes, { type: 'definition' }>>();
  let tree: Root;
  if (mode === 'conversation') {
    const options = gfm ? (math ? gfmMathOptions : gfmOptions) : (math ? basicMathOptions : basicOptions);
    const interpreted = interpretMarkdown(source, options);
    tree = interpreted.tree;
    if (math) markDisplayMath(tree);
    if (interpreted.definitions.length === 0) return tree;
    for (const def of interpreted.definitions) {
      const key = def.identifier.toUpperCase();
      if (!definitions.has(key)) definitions.set(key, def);
    }
  } else {
    const parser = gfm ? (math ? standardGfmMathParser : standardGfmParser) : (math ? standardMathParser : standardBasicParser);
    tree = parser.parse(source);
    if (math) markDisplayMath(tree);
    // Resolve once in AST form so selected roots retain global, first-wins references.
    const stack: Nodes[] = [tree];
    while (stack.length) {
      const node = stack.pop()!;
      if (node.type === 'definition' && !definitions.has(node.identifier.toUpperCase())) {
        definitions.set(node.identifier.toUpperCase(), node);
      }
      if ('children' in node) for (let i = node.children.length - 1; i >= 0; i--) stack.push(node.children[i]!);
    }
    if (definitions.size === 0) return tree;
  }
  const parents: Nodes[] = [tree];
  while (parents.length) {
    const parent = parents.pop()!;
    if (!('children' in parent)) continue;
    for (let i = 0; i < parent.children.length; i++) {
      const node = parent.children[i]!;
      if (node.type === 'linkReference' || node.type === 'imageReference') {
        const definition = definitions.get(node.identifier.toUpperCase());
        if (definition) {
          const replacement = node.type === 'linkReference'
            ? { type: 'link' as const, children: node.children, url: definition.url, title: definition.title, position: node.position }
            : { type: 'image' as const, alt: node.alt, url: definition.url, title: definition.title, position: node.position };
          parent.children[i] = replacement;
        }
      }
      parents.push(node);
    }
  }
  return tree;
}

