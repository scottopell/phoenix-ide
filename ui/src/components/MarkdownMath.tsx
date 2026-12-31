import { useMemo, type ComponentPropsWithoutRef } from 'react';
import type { ExtraProps } from 'react-markdown';
import { markdownMathProperties, renderMarkdownMath } from './markdownMathPresentation';
import 'katex/dist/katex.min.css';
import './MarkdownMath.css';

export function MarkdownMath({ node, ...props }: ComponentPropsWithoutRef<'span'> & ExtraProps) {
  const { tex, display } = markdownMathProperties(node?.properties) ?? {};
  const html = useMemo(() => tex === undefined ? null : renderMarkdownMath(tex, display ?? false), [tex, display]);
  if (tex === undefined) return <span {...props} />;
  const className = display ? 'markdown-math-display' : 'markdown-math-inline';
  // Only KaTeX-generated markup reaches this sink; TeX cannot add HTML or URLs.
  if (html !== null) return <span className={className} dangerouslySetInnerHTML={{ __html: html }} />;
  return <span className={`${className} markdown-math-source`}>{props.children}</span>;
}
