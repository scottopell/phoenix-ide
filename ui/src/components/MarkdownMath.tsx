import { useMemo, type ComponentPropsWithoutRef } from 'react';
import type { ExtraProps } from 'react-markdown';
import { ParseError, renderToString } from 'katex';
import 'katex/dist/katex.min.css';
import './MarkdownMath.css';

export function MarkdownMath({ node, ...props }: ComponentPropsWithoutRef<'span'> & ExtraProps) {
  const tex = node?.properties['dataMathTex'];
  const source = node?.properties['dataMathSource'];
  const display = node?.properties['dataMathDisplay'] === 'true';
  const html = useMemo(() => {
    if (typeof tex !== 'string') return null;
    try {
      return renderToString(tex, { displayMode: display, trust: false, strict: 'error', maxSize: 20 });
    } catch (error) {
      if (error instanceof ParseError || error instanceof RangeError) return null;
      throw error;
    }
  }, [tex, display]);
  if (typeof source !== 'string') return <span {...props} />;
  const className = display ? 'markdown-math-display' : 'markdown-math-inline';
  // Only KaTeX-generated markup reaches this sink; TeX cannot add HTML or URLs.
  if (html !== null) return <span className={className} dangerouslySetInnerHTML={{ __html: html }} />;
  return <span className={`${className} markdown-math-source`}>{source}</span>;
}
