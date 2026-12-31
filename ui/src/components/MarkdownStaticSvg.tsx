import { useEffect, useState, type ComponentPropsWithoutRef } from 'react';
import type { ExtraProps } from 'react-markdown';
import { SVG_SOURCE } from './remarkStaticSvg';
import './MarkdownStaticSvg.css';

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
