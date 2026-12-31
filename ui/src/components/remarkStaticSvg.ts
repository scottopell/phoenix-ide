import type { Nodes, Root } from 'mdast';
import type { Plugin } from 'unified';

export const SVG_SOURCE = 'dataPhoenixStaticSvg';
interface StaticSvgBlock extends Pick<Root, 'position'> {
  type: 'staticSvgBlock';
  data: { hName: 'div'; hProperties: Record<typeof SVG_SOURCE, string> };
}

declare module 'mdast' {
  interface RootContentMap { staticSvgBlock: StaticSvgBlock }
  interface BlockContentMap { staticSvgBlock: StaticSvgBlock }
}

function hasClosingSvg(source: string): boolean {
  let end = source.length;
  let trailingComments = source.length;
  for (const token of source.matchAll(/<!--[\s\S]*?-->|<!\[CDATA\[[\s\S]*?\]\]>|<!--|<!\[CDATA\[/gu)) {
    if (token[0] === '<!--' || token[0] === '<![CDATA[') return false;
    if (token[0].startsWith('<!--')) {
      if (source.slice(end, token.index).trim() || trailingComments === source.length) trailingComments = token.index;
    } else {
      trailingComments = source.length;
    }
    end = token.index + token[0].length;
  }
  const markup = source.slice(0, source.slice(end).trim() ? source.length : trailingComments).trimEnd();
  return /<\/svg\s*>$/u.test(markup) || /^<svg(?:[^'"<>]|"[^"]*"|'[^']*')*\/>$/u.test(markup);
}

// Classify HTML blocks before remark-rehype flattens tight list paragraphs.
// Only the validator can turn the marked source into an image.
export const remarkStaticSvg: Plugin<[], Root> = () => (tree) => {
  function rewrite(node: Nodes): Nodes {
    if (!('children' in node)) return node;
    const flow = node.type === 'root' || node.type === 'blockquote' || node.type === 'listItem'
      || node.type === 'footnoteDefinition' || node.type === 'disclosureDetails';
    const children = node.children.map((child) => {
      if (flow && child.type === 'html') {
        const source = child.value.trim();
        if (/^<svg(?=[\s/>])/u.test(source) && hasClosingSvg(source)) {
          return {
            type: 'staticSvgBlock',
            data: { hName: 'div', hProperties: { [SVG_SOURCE]: source } },
            ...(child.position ? { position: child.position } : {}),
          } satisfies StaticSvgBlock;
        }
      }
      return rewrite(child);
    });
    return children.some((child, i) => child !== node.children[i]) ? { ...node, children } as Nodes : node;
  }
  return rewrite(tree) as Root;
};
