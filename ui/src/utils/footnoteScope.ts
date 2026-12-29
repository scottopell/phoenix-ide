import { useId, useMemo, type ComponentProps } from 'react';
import type ReactMarkdown from 'react-markdown';

type HastElement = {
  type?: string;
  properties?: Record<string, unknown>;
  children?: HastElement[];
};

type MarkdownRehypeOptions = NonNullable<ComponentProps<typeof ReactMarkdown>['remarkRehypeOptions']>;
type MarkdownRehypePlugins = NonNullable<ComponentProps<typeof ReactMarkdown>['rehypePlugins']>;

export function sanitizeFootnoteScope(raw: string): string {
  const cleaned = raw.replace(/[^a-zA-Z0-9_-]/g, '').toLowerCase();
  return cleaned || 'block';
}

export function footnoteClobberPrefix(scope: string): string {
  return `user-content-md-${sanitizeFootnoteScope(scope)}-`;
}

export function footnoteLabelId(scope: string): string {
  return `${footnoteClobberPrefix(scope)}footnote-label`;
}

function rewriteFootnoteLabels(node: HastElement, labelId: string): void {
  const props = node.properties;
  if (props) {
    if (props['id'] === 'footnote-label') {
      props['id'] = labelId;
      props['dataFootnoteLabel'] = 'true';
    }
    const describedBy = props['ariaDescribedBy'];
    if (typeof describedBy === 'string') {
      props['ariaDescribedBy'] = describedBy
        .split(/\s+/)
        .map((token) => (token === 'footnote-label' ? labelId : token))
        .join(' ');
    } else if (Array.isArray(describedBy)) {
      props['ariaDescribedBy'] = describedBy.map((token) =>
        token === 'footnote-label' ? labelId : token,
      );
    }
  }
  if (Array.isArray(node.children)) {
    for (const child of node.children) {
      rewriteFootnoteLabels(child, labelId);
    }
  }
}

export function rehypeScopeFootnoteLabels(options: { labelId: string }) {
  return (tree: HastElement) => {
    rewriteFootnoteLabels(tree, options.labelId);
  };
}

export function createScopedFootnoteProps(
  scope: string,
  baseRemarkRehypeOptions?: ComponentProps<typeof ReactMarkdown>['remarkRehypeOptions'],
  baseRehypePlugins?: ComponentProps<typeof ReactMarkdown>['rehypePlugins'],
): {
  remarkRehypeOptions: MarkdownRehypeOptions;
  rehypePlugins: MarkdownRehypePlugins;
} {
  const clobberPrefix = footnoteClobberPrefix(scope);
  const labelId = `${clobberPrefix}footnote-label`;
  const remarkRehypeOptions: MarkdownRehypeOptions = {
    ...(baseRemarkRehypeOptions ?? {}),
    clobberPrefix,
  };
  const rehypePlugins: MarkdownRehypePlugins = [
    ...(baseRehypePlugins ?? []),
    [rehypeScopeFootnoteLabels, { labelId }] as unknown as MarkdownRehypePlugins[number],
  ];
  return { remarkRehypeOptions, rehypePlugins };
}

export function useScopedFootnoteProps(
  explicitScope?: string | undefined,
  baseRemarkRehypeOptions?: ComponentProps<typeof ReactMarkdown>['remarkRehypeOptions'],
  baseRehypePlugins?: ComponentProps<typeof ReactMarkdown>['rehypePlugins'],
) {
  const reactId = useId();
  const scope = explicitScope ?? reactId;
  return useMemo(
    () => createScopedFootnoteProps(scope, baseRemarkRehypeOptions, baseRehypePlugins),
    [scope, baseRemarkRehypeOptions, baseRehypePlugins],
  );
}
