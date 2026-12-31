import { ParseError, renderToString } from 'katex';

export function renderMarkdownMath(tex: string, display: boolean): string | null {
  try {
    return renderToString(tex, { displayMode: display, trust: false, strict: 'error', maxSize: 20 });
  } catch (error) {
    if (error instanceof ParseError || error instanceof RangeError) return null;
    throw error;
  }
}

export function markdownMathProperties(properties: Record<string, unknown> | undefined) {
  const tex = properties?.['dataMathTex'];
  return typeof tex === 'string' ? { tex, display: properties?.['dataMathDisplay'] === 'true' } : null;
}

const NON_LINEAR = new Set(['mfrac', 'msub', 'msup', 'msubsup', 'mmultiscripts', 'mover', 'munder', 'munderover', 'mroot', 'mtable', 'mtr', 'mtd']);

/** Search the generated MathML expression, not its TeX annotation or duplicate visual HTML. */
export function searchableMarkdownMath(tex: string, display: boolean): { text: string; breaks: number[] } | null {
  const html = renderMarkdownMath(tex, display);
  if (html === null) return null;
  const expression = new DOMParser().parseFromString(html, 'text/html').querySelector('math > semantics')?.firstElementChild;
  let length = 0;
  const parts: string[] = [];
  const breaks = new Set<number>();
  const visit = (node: Element) => {
    if (node.localName === 'mphantom' || node.localName === 'mspace') {
      breaks.add(length);
      return;
    }
    if (node.children.length === 0) {
      const text = (node.textContent ?? '').replace(/[\u2061-\u2064]/g, '').replaceAll('\u00a0', ' ');
      parts.push(text);
      length += text.length;
      return;
    }
    const split = NON_LINEAR.has(node.localName);
    for (const child of node.children) {
      if (split) breaks.add(length);
      visit(child);
    }
    if (split) breaks.add(length);
  };
  if (expression) visit(expression);
  return { text: parts.join(''), breaks: [...breaks] };
}
