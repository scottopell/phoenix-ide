import { useContext, useMemo, type ComponentProps } from 'react';
import ReactMarkdown from 'react-markdown';
import type { Root } from 'mdast';
import { remarkDetails } from './remarkDetails';
import { remarkConversationTranscriptLinks } from './conversationMarkdownImages';
import { prepareMarkdown, type MarkdownMode } from './prepareMarkdown';
import { MarkdownMath } from './MarkdownMath';
import { MarkdownStaticSvg } from './MarkdownStaticSvg';
import { remarkStaticSvg } from './remarkStaticSvg';
import { MarkdownDetails, MarkdownSummary } from './MarkdownDetails';
import { SvgArtifactAccessContext } from '../contexts/SvgArtifactAccessContext';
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
  const inlineSvg = useContext(SvgArtifactAccessContext).kind === 'owner' && mode === 'conversation';
  const plugins = useMemo(() => [
    [remarkDetails, { tree: prepared }],
    ...(mode === 'conversation' ? [remarkConversationTranscriptLinks] : []),
    ...(inlineSvg ? [remarkStaticSvg] : []),
  ] as NonNullable<ComponentProps<typeof ReactMarkdown>['remarkPlugins']>, [prepared, mode, inlineSvg]);
  const mapped = useMemo(() => ({
    span: MarkdownMath,
    ...(inlineSvg ? { div: MarkdownStaticSvg } : {}),
    ...components,
    ...(mode === 'conversation' ? disclosureComponents : {}),
  }), [components, mode, inlineSvg]);
  const scopedFootnotes = useScopedFootnoteProps(footnoteScope, remarkRehypeOptions, rehypePlugins);
  return (
    <ReactMarkdown
      {...props}
      remarkPlugins={plugins}
      remarkRehypeOptions={scopedFootnotes.remarkRehypeOptions}
      rehypePlugins={scopedFootnotes.rehypePlugins}
      components={mapped}
    >
      {children}
    </ReactMarkdown>
  );
}
