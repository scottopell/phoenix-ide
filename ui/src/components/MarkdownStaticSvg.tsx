import { useEffect, useState, type ComponentPropsWithoutRef } from 'react';
import type { ExtraProps } from 'react-markdown';
import type { HastNode } from './viewer-find/markdownFindMarks';
import './MarkdownStaticSvg.css';

const SVG_SOURCE = 'dataPhoenixStaticSvg';
const FLOW_CONTAINERS = new Set(['blockquote', 'li', 'details', 'section']);

// Raw Markdown HTML is not parsed into DOM. Only complete SVG blocks get the
// dedicated image renderer; the server is the authority on what SVG is safe.
export function rehypeStaticSvg() {
  return (tree: HastNode) => {
    function visit(parent: HastNode) {
      const flow = parent.type === 'root' || FLOW_CONTAINERS.has(parent.tagName ?? '');
      if (!parent.children) return;
      parent.children = parent.children.map((node) => {
        const source = node.type === 'raw' ? node.value?.trim() : undefined;
        if (flow && source && /^<svg(?=[\s/>])/u.test(source)
          && (/<\/svg\s*>$/u.test(source) || /^<svg[^>]*\/>$/u.test(source))) {
          return { type: 'element', tagName: 'div', properties: { [SVG_SOURCE]: source }, children: [],
            ...(node.position ? { position: node.position } : {}) };
        }
        visit(node);
        return node;
      });
    }
    visit(tree);
  };
}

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
