import type { Nodes, Root } from 'mdast';
import type { Extension as FromMarkdownExtension } from 'mdast-util-from-markdown';
import { mathFromMarkdown } from 'mdast-util-math';
import { math } from 'micromark-extension-math';
import type { Construct, Extension } from 'micromark-util-types';
import type {} from 'remark-parse';
import type { Plugin } from 'unified';

const mathText = math().text![36] as Construct;

// Use paired text delimiters, not the fence rule (which accepts EOF as a
// closing fence). A standalone double-dollar pair becomes display math below.
export const mathSyntax: Extension = {
  text: {
    36: {
      ...mathText,
      tokenize(effects, ok, nok) {
        const start = this.events.length;
        return mathText.tokenize.call(this, effects, (next) => {
          const [, token] = this.events[start]!;
          const raw = this.sliceSerialize(token);
          const double = raw.startsWith('$$');
          if (double) {
            if (raw.startsWith('$$$') || !raw.slice(2, -2).trim()) return nok(next);
          } else {
            // Like Pandoc, don't use spaces beside single-dollar delimiters
            // or treat the dollar starting the next price as a closer.
            if (!/^\$\S(?:[^\r\n]*\S)?\$$/.test(raw) || (next !== null && next >= 48 && next <= 57)) return nok(next);
          }
          const end = raw.length - (double ? 2 : 1);
          let slash = end;
          while (raw.charCodeAt(slash - 1) === 92) slash--;
          return (end - slash) % 2 === 0 ? ok(next) : nok(next);
        }, nok);
      },
    },
  },
};

const standardCompiler = mathFromMarkdown();
export const mathCompiler: FromMarkdownExtension = {
  ...standardCompiler,
  exit: {
    ...standardCompiler.exit,
    mathText(token) {
      const value = this.resume();
      const node = this.stack[this.stack.length - 1];
      if (node?.type !== 'inlineMath') throw new Error('Expected inline math');
      this.exit(token);
      node.value = value;
      node.data = {
        hName: 'span',
        hProperties: { dataMathSource: this.sliceSerialize(token), dataMathTex: node.value },
        hChildren: [],
      };
    },
  },
};

export const remarkMathSyntax: Plugin<[], Root> = function () {
  const data = this.data();
  (data.micromarkExtensions ??= []).push(mathSyntax);
  (data.fromMarkdownExtensions ??= []).push(mathCompiler);
  return markDisplayMath;
};

export function markDisplayMath(tree: Root): void {
  const stack: Nodes[] = [tree];
  while (stack.length) {
    const node = stack.pop()!;
    if (node.type === 'paragraph' && node.children.length === 1) {
      const only = node.children[0];
      if (only?.type === 'inlineMath') {
        const properties = only.data?.hProperties;
        if (typeof properties?.['dataMathSource'] === 'string' && properties['dataMathSource'].startsWith('$$')) {
          properties['dataMathDisplay'] = 'true';
        }
      }
    }
    if ('children' in node) for (const child of node.children) stack.push(child);
  }
}
