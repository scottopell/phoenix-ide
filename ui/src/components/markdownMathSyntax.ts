import type { Nodes, Root } from 'mdast';
import type {} from 'mdast-util-math';
import type { Extension as FromMarkdownExtension } from 'mdast-util-from-markdown';
import { normalizeIdentifier } from 'micromark-util-normalize-identifier';
import type { Code, Extension, State } from 'micromark-util-types';
import type {} from 'remark-parse';
import type { Plugin } from 'unified';

declare module 'micromark-util-types' {
  interface TokenTypeMap { phoenixMathLineEnding: 'phoenixMathLineEnding'; phoenixMathData: 'phoenixMathData'; phoenixMath: 'phoenixMath' }
}

const DOLLAR = 36;
const BACKSLASH = 92;
const BACKTICK = 96;
const LEFT_PAREN = 40;
const LEFT_BRACKET = 91;
const RIGHT_BRACKET = 93;
const isDigit = (code: Code) => code !== null && code >= 48 && code <= 57;
const lineEnd = (code: Code) => code === -3 || code === -4 || code === -5;

export const mathSyntax: Extension = {
  text: {
    [DOLLAR]: {
      name: 'phoenixMath',
      previous(code) {
        return code !== DOLLAR || this.events.at(-1)?.[1].type === 'characterEscape';
      },
      tokenize(effects, ok, nok) {
        let width = 0;
        let closing = 0;
        let escaped = false;
        let brackets = 0;
        let dataOpen = false;
        const consumeData = (code: Code) => {
          if (!dataOpen) {
            effects.enter('phoenixMathData');
            dataOpen = true;
          }
          effects.consume(code);
        };
        const endData = () => {
          if (dataOpen) effects.exit('phoenixMathData');
          dataOpen = false;
        };
        const start: State = (code) => {
          const token = effects.enter('phoenixMath');
          const open: State = (next) => {
            if (next !== DOLLAR) return body(next);
            if (++width > 2) return nok(next);
            consumeData(next);
            return open;
          };
          const body: State = (next) => {
            if (next === null || next === BACKTICK || (width === 1 && lineEnd(next))) return nok(next);
            if (!escaped) {
              if (next === DOLLAR) return close(next);
              if (next === LEFT_BRACKET) brackets++;
              if (next === RIGHT_BRACKET) {
                if (brackets > 0) brackets--;
                else {
                  const label = this.events.findLast(([, event]) =>
                    (event.type === 'labelLink' || event.type === 'labelImage')
                    && !event._balanced && !event._inactive
                  )?.[1];
                  if (label) {
                    const identifier = normalizeIdentifier(this.sliceSerialize({ start: label.end, end: this.now() }));
                    if (this.parser.defined.includes(identifier)) return nok(next);
                    consumeData(next);
                    // Keep link destinations outside math, but allow mixed-bound intervals like (0,1].
                    return (after) => after === LEFT_PAREN || after === LEFT_BRACKET ? nok(after) : body(after);
                  }
                }
              }
            }
            escaped = next === BACKSLASH && !escaped;
            if (lineEnd(next)) {
              endData();
              effects.enter('phoenixMathLineEnding');
              effects.consume(next);
              effects.exit('phoenixMathLineEnding');
            } else consumeData(next);
            return body;
          };
          const close: State = (next) => {
            if (next === DOLLAR) {
              closing++;
              consumeData(next);
              return close;
            }
            if (closing < width) {
              closing = 0;
              return body(next);
            }
            if (closing !== width) return nok(next);
            endData();
            effects.exit('phoenixMath');
            const tex = this.sliceSerialize(token).slice(width, -width);
            if (!tex.trim()) return nok(next);
            if (width === 1) {
              if (tex !== tex.trim() || isDigit(next)) return nok(next);
              const amount = /^\d[\d.,]*/.exec(tex)?.[0];
              if (amount) {
                const startsWord = next !== null && next > 0 && /[\p{L}\\]/u.test(String.fromCharCode(next));
                // Reject price-like prose before another dollar without ruling out numeric arithmetic.
                const afterAmount = tex.slice(amount.length);
                if (startsWord || /^(?:\s*\)|\s+\p{L}{3})|\($/u.test(afterAmount)) return nok(next);
              }
            }
            return ok(next);
          };
          return open(code);
        };
        return start;
      },
    },
  },
};

export const mathCompiler: FromMarkdownExtension = {
  enter: {
    phoenixMath(token) {
      const source = this.sliceSerialize(token);
      const width = source.startsWith('$$') ? 2 : 1;
      const value = source.slice(width, -width).trim();
      this.enter({
        type: 'inlineMath', value,
        data: {
          hName: 'span',
          hProperties: { dataMathTex: value, ...(width === 2 ? { dataMathPair: 'double' } : {}) },
          hChildren: [{ type: 'text', value: source }],
        },
      }, token);
    },
  },
  exit: { phoenixMath(token) { this.exit(token); } },
};

export function mathSource(node: Extract<Nodes, { type: 'inlineMath' }>): string {
  const child = node.data?.hChildren?.[0];
  return child?.type === 'text' ? child.value : node.value;
}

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
    if (node.type === 'paragraph') {
      node.children.forEach((child, index, siblings) => {
        if (child.type !== 'inlineMath' || child.data?.hProperties?.['dataMathPair'] !== 'double') return;
        if (!child.position) return;
        const { start, end } = child.position;
        const previous = siblings[index - 1];
        const next = siblings[index + 1];
        const before = previous?.position?.end;
        const after = next?.position?.start;
        const startsLine = !before || before.line < start.line || before.column === 1
          || (previous.type === 'text' && /[\r\n][ \t]*$/.test(previous.value));
        const endsLine = !after || after.line > end.line
          || (next.type === 'break' && (next.position?.end.line ?? end.line) > end.line)
          || (next.type === 'text' && /^[ \t]*[\r\n]/.test(next.value));
        if (startsLine && endsLine) child.data.hProperties['dataMathDisplay'] = 'true';
      });
    }
    if ('children' in node) for (const child of node.children) stack.push(child);
  }
}
