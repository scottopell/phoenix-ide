import { useMemo, type ComponentProps } from 'react';
import ReactMarkdown from 'react-markdown';
import type { Root } from 'mdast';
import { remarkDetails } from './remarkDetails';
import { remarkConversationTranscriptLinks } from './conversationMarkdownImages';
import { prepareMarkdown, type MarkdownMode } from './prepareMarkdown';
import { MarkdownMath } from './MarkdownMath';
import { MarkdownStaticSvg, rehypeStaticSvg } from './MarkdownStaticSvg';
import { MarkdownDetails, MarkdownSummary } from './MarkdownDetails';
import { useScopedFootnoteProps } from '../utils/footnoteScope';

const disclosureComponents = { details: MarkdownDetails, summary: MarkdownSummary };

type Props = Omit<ComponentProps<typeof ReactMarkdown>, 'remarkPlugins'> & {
  mode: MarkdownMode;
  tree?: Root | undefined;
  footnoteScope?: string | undefined;
};
export function MarkdownRenderer({
  mode,
  tree,
  footnoteScope,
  children,
  components,
  remarkRehypeOptions,
  rehypePlugins,
  ...props
}: Props) {
  const prepared = useMemo(() => tree ?? prepareMarkdown(children ?? '', mode), [tree, children, mode]);
  const plugins = useMemo(() => [
    [remarkDetails, { tree: prepared }],
    ...(mode === 'conversation' ? [remarkConversationTranscriptLinks] : []),
  ] as NonNullable<ComponentProps<typeof ReactMarkdown>['remarkPlugins']>, [prepared, mode]);
  const mapped = useMemo(() => ({
    span: MarkdownMath,
    ...(mode === 'conversation' ? { div: MarkdownStaticSvg } : {}),
    ...components,
    ...(mode === 'conversation' ? disclosureComponents : {}),
  }), [components, mode]);
  const scopedFootnotes = useScopedFootnoteProps(footnoteScope, remarkRehypeOptions, rehypePlugins);
  const svgPlugins = useMemo(() => mode === 'conversation'
    ? [...(scopedFootnotes.rehypePlugins ?? []), rehypeStaticSvg]
    : scopedFootnotes.rehypePlugins, [mode, scopedFootnotes.rehypePlugins]);
  return (
    <ReactMarkdown
      {...props}
      remarkPlugins={plugins}
      remarkRehypeOptions={scopedFootnotes.remarkRehypeOptions}
      rehypePlugins={svgPlugins}
      components={mapped}
    >
      {children}
    </ReactMarkdown>
  );
}
