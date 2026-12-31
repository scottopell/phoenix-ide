import { useEffect, useState, type ComponentPropsWithoutRef } from 'react';
import type { ExtraProps } from 'react-markdown';
import type { Nodes, Root } from 'mdast';
import type { Plugin } from 'unified';
import './MarkdownStaticSvg.css';

const SVG_SOURCE = 'dataPhoenixStaticSvg';
interface StaticSvgBlock extends Pick<Root, 'position'> {
  type: 'staticSvgBlock';
  data: { hName: 'div'; hProperties: Record<typeof SVG_SOURCE, string> };
}

declare module 'mdast' {
  interface RootContentMap { staticSvgBlock: StaticSvgBlock }
  interface BlockContentMap { staticSvgBlock: StaticSvgBlock }
}

function hasClosingSvg(source: string): boolean {
  let markup = source;
  while (markup.endsWith('-->')) {
    const comment = markup.lastIndexOf('<!--');
    if (comment === -1) return false;
    markup = markup.slice(0, comment).trimEnd();
  }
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

type Result = { source: string; url: string | null };

function StaticSvgImage({ source }: { source: string }) {
  const [result, setResult] = useState<Result>();
  const [brokenUrl, setBrokenUrl] = useState<string>();
  useEffect(() => {
    const controller = new AbortController();
    let url: string | undefined;
    async function load() {
      try {
        const response = await fetch('/api/markdown/static-svg', {
          method: 'POST', body: source, signal: controller.signal, credentials: 'same-origin', redirect: 'error',
        });
        if (!response.ok || response.headers.get('Content-Type') !== 'image/svg+xml') throw new Error('SVG unavailable');
        const blob = await response.blob();
        if (controller.signal.aborted) return;
        url = URL.createObjectURL(blob);
        setResult({ source, url });
      } catch {
        if (!controller.signal.aborted) setResult({ source, url: null });
      }
    }
    void load();
    return () => {
      controller.abort();
      if (url) URL.revokeObjectURL(url);
    };
  }, [source]);

  const current = result?.source === source ? result : undefined;
  if (current?.url && current.url !== brokenUrl) {
    return <img className="markdown-static-svg" src={current.url} alt="SVG illustration" onError={() => setBrokenUrl(current.url ?? undefined)} />;
  }
  if (!current) return <div className="markdown-static-svg-status">Loading SVG illustration…</div>;
  return <details className="markdown-static-svg-status">
    <summary>SVG illustration unavailable. Show source</summary>
    <pre>{source}</pre>
  </details>;
}

export function MarkdownStaticSvg({ node, ...props }: ComponentPropsWithoutRef<'div'> & ExtraProps) {
  const source = node?.properties[SVG_SOURCE];
  if (typeof source !== 'string') return <div {...props} />;
  return <StaticSvgImage source={source} />;
}
