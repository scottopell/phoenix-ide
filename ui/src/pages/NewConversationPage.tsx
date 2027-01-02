import { lazy, Suspense, useCallback, useEffect, useRef, useState, KeyboardEvent, ClipboardEvent, ChangeEvent, DragEvent } from 'react';
import { ManagedProjectRecoveryReview, ManagedProjects } from '../components/Projects/ManagedProjects';
import { useNavigate } from 'react-router-dom';
import { ImageAttachments } from '../components/ImageAttachments';
import { ConversationSettings } from '../components/ConversationSettings';
import { ProjectBlueprintQualification } from '../components/Projects/ProjectBlueprintQualification';
import { useDictation } from '../components/VoiceInput/VoiceRecorder';
import { PaneDivider } from '../components/PaneDivider';
import { SUPPORTED_IMAGE_TYPES } from '../utils/images';
import { ExpansionError, api, type LlmLanguageCatalogEntry, type ProductConversationCreationAllowedActionView, type ProductConversationCreationRecoveryRow } from '../api';
import { useCreateConversation } from '../hooks/useCreateConversation';
import './NewConversationPage.css';
import { recoveryDiscoveryDelay } from './recoveryPolling';
import { useResizablePane } from '../hooks/useResizablePane';
import { useIsDesktop, useMediaQuery } from '../hooks/useMediaQuery';
import { useInlineReferences } from '../hooks';

// Lazy: xterm + addon are a non-trivial bundle slice. Deferred behind the
// `everExpanded` gate below — the dynamic import only fires once the user
// expands the global terminal pane, at which point we keep TerminalPanel
// mounted so the WebSocket and shell state survive subsequent collapse/expand.
const TerminalPanel = lazy(() =>
  import('../components/TerminalPanel').then((m) => ({ default: m.TerminalPanel })),
);

const GLOBAL_TERMINAL_COLLAPSED_PX = 32;
const DIRECT_CREATION_RESOLUTION = { kind: 'direct' } as const;

function recoveryStatusLabel(status: string): string {
  switch (status) {
    case 'accepted': return 'Queued';
    case 'claimed': return 'Starting';
    case 'retry_scheduled': return 'Retrying';
    case 'cancelling': return 'Cancelling';
    case 'deletion_pending': return 'Discarding';
    case 'cleanup_ambiguous': return 'Cleanup needs attention';
    case 'failed': return 'Failed';
    case 'cancelled': return 'Cancelled';
    case 'delivery_failed': return 'Needs retry';
    case 'delivery_pending': return 'Finishing';
    default: return status;
  }
}

function recoveryActionLabel(action: ProductConversationCreationAllowedActionView): string {
  switch (action) {
    case 'cancel': return 'Cancel';
    case 'retry_delivery': return 'Retry';
    case 'delete': return 'Discard';
    case 'start_over': return 'Start over';
  }
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function NewConversationFileChips({ files, onRemove }: { files: File[]; onRemove: (index: number) => void }) {
  if (files.length === 0) return null;
  return (
    <div className="file-attachments" aria-label="Attached files">
      {files.map((file, index) => (
        <div key={`${file.name}-${file.size}-${index}`} className="file-attachment-chip">
          <span className="file-attachment-icon">📎</span>
          <span className="file-attachment-name" title={file.name}>{file.name}</span>
          <span className="file-attachment-size">{formatBytes(file.size)}</span>
          <button
            type="button"
            className="file-attachment-remove"
            onClick={() => onRemove(index)}
            title="Remove attachment"
            aria-label={`Remove attachment ${file.name}`}
          >
            x
          </button>
        </div>
      ))}
    </div>
  );
}

function ProductCreationRecoveryList({
  rows,
  busyRequestId,
  startOverBlocked,
  actionErrors,
  onAction,
  canLoadMore,
  onLoadMore,
}: {
  rows: ProductConversationCreationRecoveryRow[];
  busyRequestId: string | null;
  startOverBlocked: boolean;
  actionErrors: Record<string, { action: ProductConversationCreationAllowedActionView; message: string }>;
  onAction: (row: ProductConversationCreationRecoveryRow, action: ProductConversationCreationAllowedActionView) => void;
  canLoadMore: boolean;
  onLoadMore: () => void;
}) {
  if (rows.length === 0) return null;
  return (
    <section className="product-creation-recovery" aria-label="Recent product creation attempts">
      <div className="product-creation-recovery__header">
        <strong>Recent starts</strong>
        <span>Resume, clean up, or start over.</span>
      </div>
      <div className="product-creation-recovery__list">
        {rows.map((row) => {
          const isBusy = busyRequestId === row.request_id;
          const actionError = actionErrors[row.request_id];
          return (
            <article key={row.request_id} className="product-creation-recovery__item">
              <div className="product-creation-recovery__summary">
                <span className={`product-creation-recovery__status product-creation-recovery__status--${row.status.replaceAll('_', '-')}`}>{recoveryStatusLabel(row.status)}</span>
                <code className="product-creation-recovery__cwd" title={row.cwd}>{row.cwd}</code>
              </div>
              <div className="product-creation-recovery__objective">{row.objective || 'Image-only request'}</div>
              <div className="product-creation-recovery__meta">
                <span>{row.model ?? 'Unknown model'}</span>
                <span>{row.effort ?? 'default effort'}</span>
              </div>
              {row.last_error && <div className="product-creation-recovery__error">{row.last_error}</div>}
              {actionError && (
                <div className="product-creation-recovery__error" role="alert">
                  {actionError.message}
                </div>
              )}
              <div className="product-creation-recovery__actions">
                {row.allowed_actions.map((action) => (
                  <button
                    key={action}
                    type="button"
                    className={`product-creation-recovery__action${action === 'delete' ? ' product-creation-recovery__action--danger' : ''}`}
                    disabled={isBusy || (action === 'start_over' && startOverBlocked)}
                    title={action === 'start_over' && startOverBlocked ? 'Resolve the current creation before starting over from another attempt' : undefined}
                    onClick={() => onAction(row, action)}
                  >
                    {recoveryActionLabel(action)}
                  </button>
                ))}
              </div>
            </article>
          );
        })}
      </div>
      {canLoadMore && (
        <button type="button" className="product-creation-recovery__action" onClick={onLoadMore}>
          Load more
        </button>
      )}
    </section>
  );
}

const RECOVERY_ADVANCING_STATUSES = new Set([
  'accepted',
  'claimed',
  'retry_scheduled',
  'cancelling',
  'delivery_pending',
]);
interface NewConversationPageProps {
  desktopMode?: boolean;
}

export function NewConversationPage({ desktopMode }: NewConversationPageProps = {}) {
  const navigate = useNavigate();
  const conv = useCreateConversation(navigate);
  const [languages, setLanguages] = useState<LlmLanguageCatalogEntry[]>([]);
  const [languageError, setLanguageError] = useState<string | null>(null);
  useEffect(() => {
    let active = true;
    api.getLlmLanguageSetting()
      .then((catalog) => { if (active) setLanguages(catalog.languages); })
      .catch(() => { if (active) setLanguageError('Language choices could not load. Phoenix is available; reload to choose another.'); });
    return () => { active = false; };
  }, []);

  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  // Inline reference autocomplete (@conversation, ./path, /skill). The composer renders
  // both a desktop and a mobile textarea (one hidden by CSS);
  // `inlineRefTextarea` tracks whichever is focused so trigger detection reads
  // the right caret.
  const inlineRefTextarea = useRef<HTMLTextAreaElement | null>(null);
  const inlineReferenceRootReady = conv.dirStatus === 'exists' && conv.isGitDir !== null;
  const ir = useInlineReferences({
    cwd: conv.cwd,
    discoveryReady: inlineReferenceRootReady,
    resolution: DIRECT_CREATION_RESOLUTION,
    // The new-conversation composer's identity is its directory: switching the
    // chosen directory resets the dropdown / inline error.
    scopeKey: conv.cwd,
    textareaRef: inlineRefTextarea,
    value: conv.draft,
    setValue: conv.updateDraft,
  });
  const handleDraftChange = (next: string) => {
    conv.updateDraft(next);
    ir.onValueChange(next);
  };
  const llmReady = conv.models === null || conv.models.llm_configured;
  const mobileRef = useRef<HTMLTextAreaElement>(null);
  const isDesktop = useIsDesktop();
  const mobileComposer = useMediaQuery('(max-width: 768px)');
  const voice = useDictation({
    enabled: llmReady && !conv.creating && !conv.savedSubmissionReadOnly,
    scope: JSON.stringify([conv.requestId, conv.cwd]),
    recoveryScope: `new:${conv.cwd}`,
    revision: conv.readDraftRevision,
    field: () => mobileComposer ? mobileRef.current : textareaRef.current,
    value: conv.draft,
    change: handleDraftChange,
  });
  const handleSend = async () => {
    if (voice.active) return;
    // The Send buttons are disabled while an expansion error is shown; gate the
    // keyboard (Enter) path too so a stale broken /skill reference can't be resubmitted
    // before it's corrected.
    if (ir.expansionError) return;
    ir.reset();
    try {
      await conv.handleSend();
    } catch (err) {
      // The create endpoint expands the first message and rejects a failed
      // `/skill` invocation with the same 422 as a chat send. Surface it inline
      // next to the composer (REQ-IR-007) instead of the page-level error,
      // which on mobile renders up in the settings area away from the input.
      if (err instanceof ExpansionError) {
        ir.setExpansionError(err.detail.error);
      }
    }
  };

  // Real-breakpoint gate for the global terminal. CSS `display:none` would
  // hide it on mobile but React effects (lazy import, WebSocket open,
  // xterm allocation) still run — pulling the singleton tmux/PTY into
  // existence even on devices where the user can't see or use it.

  // Global terminal split-pane. Persistence key is distinct from the
  // per-conversation terminal so the two heights don't fight. Default
  // collapsed: opt-in surface, mirrors ConversationPage's default.
  const terminalPane = useResizablePane({
    key: 'global-terminal-height',
    min: GLOBAL_TERMINAL_COLLAPSED_PX,
    max: () => Math.min(800, Math.floor(window.innerHeight * 0.75)),
    defaultSize: 300,
    collapseThreshold: 60,
    defaultCollapsed: true,
  });

  // Defer mounting TerminalPanel until first expand. The lazy chunk import,
  // WebSocket open, and xterm allocation all happen inside TerminalPanel's
  // mount effect; without this gate, a user who never expands the pane
  // still pays for all of it on every visit to /new. Once mounted, the
  // panel stays mounted so collapse/expand preserves shell state.
  const [everExpanded, setEverExpanded] = useState(!terminalPane.collapsed);
  const [recoveryRows, setRecoveryRows] = useState<ProductConversationCreationRecoveryRow[]>([]);
  const [recoveryBusyRequestId, setRecoveryBusyRequestId] = useState<string | null>(null);
  const [recoveryActionErrors, setRecoveryActionErrors] = useState<Record<string, {
    action: ProductConversationCreationAllowedActionView;
    message: string;
  }>>({});
  const [recoveryNextCursor, setRecoveryNextCursor] = useState<string | null>(null);
  const recoveryRequestSequence = useRef(0);
  const recoveryLoadedPages = useRef(1);
  const recoveryLoadingMore = useRef(false);
  const recoveryRowsProjection = useRef<ProductConversationCreationRecoveryRow[]>([]);

  const refreshRecoveryRows = useCallback(async () => {
    if (recoveryLoadingMore.current) return;
    const sequence = ++recoveryRequestSequence.current;
    try {
      const pages = [];
      let cursor: string | null = null;
      let nextCursor: string | null = "first";
      for (let page = 0; page < recoveryLoadedPages.current && nextCursor !== null; page += 1) {
        const response = await api.listProductConversationCreations(cursor);
        pages.push(...response.product_creations);
        nextCursor = response.next_cursor ?? null;
        cursor = nextCursor;
      }
      if (sequence !== recoveryRequestSequence.current) return;
      recoveryRowsProjection.current = pages;
      setRecoveryRows(pages);
      setRecoveryNextCursor(nextCursor);
    } catch {
      // Retain the last durable projection so active-row polling keeps retrying.
    }
  }, []);

  const loadMoreRecoveryRows = useCallback(async () => {
    if (recoveryNextCursor === null || recoveryLoadingMore.current) return;
    recoveryLoadingMore.current = true;
    const sequence = ++recoveryRequestSequence.current;
    try {
      const response = await api.listProductConversationCreations(recoveryNextCursor);
      if (sequence !== recoveryRequestSequence.current) return;
      setRecoveryRows((rows) => {
        const next = [...rows, ...response.product_creations];
        recoveryRowsProjection.current = next;
        return next;
      });
      recoveryLoadedPages.current += 1;
      setRecoveryNextCursor(response.next_cursor ?? null);
    } finally {
      recoveryLoadingMore.current = false;
    }
  }, [recoveryNextCursor]);

  useEffect(() => {
    void refreshRecoveryRows();
  }, [conv.creating, refreshRecoveryRows]);

  useEffect(() => {
    let stopped = false;
    let timeout: number | undefined;
    let discoveryAttempt = 0;
    if (conv.creating) return;
    const schedule = () => {
      const canAdvance = recoveryRowsProjection.current.some((row) =>
        RECOVERY_ADVANCING_STATUSES.has(row.status));
      const delay = recoveryDiscoveryDelay(discoveryAttempt++, canAdvance);
      timeout = window.setTimeout(async () => {
        await refreshRecoveryRows();
        if (!stopped) schedule();
      }, delay);
    };
    schedule();
    return () => {
      stopped = true;
      if (timeout !== undefined) window.clearTimeout(timeout);
    };
  }, [conv.creating, refreshRecoveryRows]);

  // Auto-resize textarea
  useEffect(() => {
    const ta = textareaRef.current;
    if (ta) {
      ta.style.height = 'auto';
      ta.style.height = Math.min(ta.scrollHeight, 200) + 'px';
    }
  }, [conv.draft]);

  // Focus textarea on mount
  useEffect(() => { textareaRef.current?.focus(); }, []);

  const handlePaste = async (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const items = e.clipboardData?.items;
    if (!items) return;
    const imageFiles: File[] = [];
    for (const item of items) {
      if (item.type.startsWith('image/')) {
        const file = item.getAsFile();
        if (file) imageFiles.push(file);
      }
    }
    if (imageFiles.length > 0) {
      e.preventDefault();
      await conv.addImages(imageFiles);
    }
  };

  const handleFileChange = async (e: ChangeEvent<HTMLInputElement>) => {
    const files = Array.from(e.target.files || []);
    if (files.length > 0) await conv.addFiles(files);
    e.target.value = '';
  };

  const handleDrop = async (e: DragEvent) => {
    if (!Array.from(e.dataTransfer.types).includes('Files')) return;
    e.preventDefault();
    conv.setIsDragOver(false);
    if (conv.missingRootRecovery) return;
    const dropped = Array.from(e.dataTransfer.files);
    if (dropped.length > 0) await conv.addFiles(dropped);
  };

  const handleDragEnter = (e: DragEvent) => {
    if (Array.from(e.dataTransfer.types).includes('Files')) {
      e.preventDefault();
      conv.setIsDragOver(true);
    }
  };

  const handleDragOver = (e: DragEvent) => {
    if (Array.from(e.dataTransfer.types).includes('Files')) {
      e.preventDefault();
      e.dataTransfer.dropEffect = 'copy';
    }
  };

  const handleDragLeave = (e: DragEvent) => {
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
      conv.setIsDragOver(false);
    }
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.nativeEvent.isComposing || ir.onKeyDown(e)) return;
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      handleSend();
    }
  };

  const createStatusText = conv.creating
    ? conv.creationObservation?.kind === 'pending'
      ? `${recoveryStatusLabel(conv.creationObservation.status)}…`
      : 'Waiting for conversation publication…'
    : null;
  const handleRecoveryAction = async (
    row: ProductConversationCreationRecoveryRow | Pick<ProductConversationCreationRecoveryRow, 'request_id'>,
    action: ProductConversationCreationAllowedActionView,
  ) => {
    if (action === 'start_over') {
      if (!('cwd' in row)) return;
      conv.startOverFromCreation(row.request_id, {
        cwd: row.cwd,
        objective: row.objective,
        model: row.model ?? null,
        effort: row.effort ?? null,
        access_plan: row.access_plan ?? null,
        workspace: row.workspace,
        images: row.images,
        llm_language: row.llm_language,
      });
      return;
    }
    setRecoveryBusyRequestId(row.request_id);
    setRecoveryActionErrors((errors) => {
      const remaining = { ...errors };
      delete remaining[row.request_id];
      return remaining;
    });
    try {
      if (action === 'cancel') await api.cancelProductConversationCreation(row.request_id);
      if (action === 'retry_delivery') await api.retryProductConversationDelivery(row.request_id);
      if (action === 'delete') {
        await api.deleteProductConversationCreation(row.request_id);
        conv.acknowledgeCreationDeletion(row.request_id);
      }
    } catch (error) {
      setRecoveryActionErrors((errors) => ({
        ...errors,
        [row.request_id]: {
          action,
          message: error instanceof Error ? error.message : `Failed to ${recoveryActionLabel(action).toLowerCase()}`,
        },
      }));
    } finally {
      conv.resumeCreationObservation(row.request_id);
      setRecoveryBusyRequestId(null);
      await refreshRecoveryRows();
    }
  };

  const exactObservation = conv.creationObservation?.kind === 'published'
    ? null : conv.creationObservation;
  const exactRow = recoveryRows.find((row) => row.request_id === exactObservation?.request_id);
  const exactError = exactObservation && recoveryActionErrors[exactObservation.request_id];
  const pendingExactError = !exactObservation && conv.activeCreationRequestId
    && !recoveryRows.some((row) => row.request_id === conv.activeCreationRequestId)
    ? recoveryActionErrors[conv.activeCreationRequestId] : undefined;
  const pendingExactRecoveryError = pendingExactError && (
    <div className="product-creation-recovery__error" role="alert">{pendingExactError.message}</div>
  );
  const exactRecovery = exactObservation && (
    <section className="product-creation-recovery" aria-label="Current creation result">
      <strong>{exactObservation.kind === 'historical_published'
        ? 'Published conversation removed'
        : exactObservation.kind === 'cancelled' ? 'Cancelled' : recoveryStatusLabel(exactObservation.status)}</strong>
      {exactObservation.kind === 'historical_published' && (
        <div>This creation was published, but its original conversation is no longer available. No live conversation can be opened from this result.</div>
      )}
      {'error' in exactObservation && exactObservation.error && (
        <div className="product-creation-recovery__error">{exactObservation.error}</div>
      )}
      {exactError && (
        <div className="product-creation-recovery__error" role="alert">{exactError.message}</div>
      )}
      <div className="product-creation-recovery__actions">
        {exactObservation.kind !== 'historical_published' && exactObservation.allowed_actions.map((action) => (
          <button
            key={action}
            type="button"
            className={`product-creation-recovery__action${action === 'delete' ? ' product-creation-recovery__action--danger' : ''}`}
            disabled={recoveryBusyRequestId === exactObservation.request_id || (action === 'start_over' && !exactRow)}
            title={action === 'start_over' && !exactRow ? 'Waiting for the original creation details' : undefined}
            onClick={() => void handleRecoveryAction(exactRow ?? exactObservation, action)}
          >
            {recoveryActionLabel(action)}
          </button>
        ))}
        {(exactObservation.kind === 'failed' || exactObservation.kind === 'cancelled' || exactObservation.kind === 'historical_published')
          && (exactObservation.kind === 'historical_published' || exactObservation.allowed_actions.length === 0
            || (exactObservation.kind === 'failed' && exactObservation.status === 'cleanup_ambiguous')) && (
          <button
            type="button"
            className="product-creation-recovery__action"
            disabled={recoveryBusyRequestId === exactObservation.request_id}
            title="Stop observing locally without deleting the server record"
            onClick={() => conv.forgetCreationObservation(exactObservation.request_id)}
          >
            Forget locally / New conversation
          </button>
        )}
      </div>
    </section>
  );
  const visibleRecoveryRows = recoveryRows.filter((row) => row.request_id !== exactObservation?.request_id);

  const displayedSavedRequest = conv.savedRequest ?? conv.missingRootRecovery?.request ?? null;
  const imageOnlyRecovery = !!displayedSavedRequest && !displayedSavedRequest.objective.trim() && !!displayedSavedRequest.images?.length;
  const inputPlaceholder = 'What would you like to work on? (@ to link a conversation)';

  return (
    <div
      className={`new-conv-page${conv.isDragOver ? ' input-area--drag-over' : ''}`}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      <input
        ref={fileInputRef}
        type="file"
        accept={SUPPORTED_IMAGE_TYPES.join(',')}
        multiple
        onChange={handleFileChange}
        style={{ display: 'none' }}
      />

      {conv.savedSubmissionReadOnly && (
        <div role="status">
          <section aria-label="Saved Project submission">
            <p>Saved Project submission — objective and attachments are read-only.</p>
            {displayedSavedRequest && <><p>Original objective: {displayedSavedRequest.objective}</p><p>Original model: {displayedSavedRequest.model}</p><p>Original attachments: {displayedSavedRequest.images?.length ?? 0}</p>
              {imageOnlyRecovery && <div>
                <p>This saved image-only request cannot be submitted or settled with current validation. Save the attachments below. The original request is checked automatically while this recovery is open and may still complete. Before starting a separate new conversation with a text objective, confirm its outcome.</p>
                {displayedSavedRequest.images!.map((image, index) => <p key={index}><a href={`data:application/octet-stream;base64,${image.data}`} download={`saved-attachment-${index + 1}.${({ 'image/png': 'png', 'image/jpeg': 'jpg', 'image/gif': 'gif', 'image/webp': 'webp' } as Record<string, string>)[image.media_type] ?? 'bin'}`}>Save original attachment {index + 1}</a></p>)}
              </div>}
            </>}
            {!conv.missingRootRecovery && !imageOnlyRecovery && <button type="button" onClick={() => void conv.handleSend()} disabled={!conv.canSend}>Submit saved request</button>}
          </section>
          {!conv.savedSubmissionReady && <span> Finishing recovery storage before leaving.</span>}
          <button type="button" disabled={!conv.savedSubmissionReady} onClick={conv.backFromSavedSubmission}>Back to ordinary draft</button>
        </div>
      )}

      {!desktopMode && (
        <header className="new-conv-header-minimal">
          <button className="back-link" onClick={() => navigate('/')}>← Back</button>
        </header>
      )}

      <main className="new-conv-main" data-app-scroll-owner>
        <ProjectBlueprintQualification />
        {!imageOnlyRecovery && <ManagedProjects key={conv.recoverySelectionVersion} onSelect={conv.selectManagedProject} onInvalidate={conv.invalidateManagedProject} />}
        {conv.missingRootRecovery && (
          <section role="status" aria-label="Project restoration recovery">
            {!imageOnlyRecovery && <><p>{conv.missingRootRecovery.guidance}</p>
            <p>Retry uses the original saved request, regardless of changes to the controls below. Choose a Project and workspace to submit the same saved objective and attachments.</p></>}
            <p>Original objective: {conv.missingRootRecovery.request.objective}</p>
            <p>Original model: {conv.missingRootRecovery.request.model}</p>
            <p>Original attachments: {conv.missingRootRecovery.request.images?.length ?? 0}</p>
            <p>Original Project: {conv.missingRootRecovery.managedProjectId}</p>
            <p>Original workspace: {conv.missingRootRecovery.request.workspace === 'use_this_checkout' ? 'Use these checkouts (shared, not isolated)' : 'Create managed worktrees'}</p>
            <p>Saved roots: {conv.missingRootRecovery.expectedRoots.map((root) => root[1]).join(' · ')}</p>
            {!imageOnlyRecovery && <ManagedProjectRecoveryReview projectId={conv.missingRootRecovery.managedProjectId} expectedRoots={conv.missingRootRecovery.expectedRoots} />}
            {!imageOnlyRecovery && <><button type="button" disabled={conv.creating} onClick={() => void conv.retryMissingRoot()}>Retry original request</button>
            <button type="button" disabled={conv.creating} onClick={() => void conv.settlePausedCreation()}>Choose a Project instead</button></>}
          </section>
        )}
        {conv.freshProjectRecoveries.length > 0 && (
          <section role="status" aria-label="Available Project recoveries">
            <p>Saved Project recoveries (choose one; ordinary drafts are left untouched):</p>
            {conv.freshProjectRecoveries.map((recovery) => {
              const originalId = recovery.kind === 'uncertain' ? recovery.recoveryOriginalRequestId ?? recovery.request.request_id : recovery.request.request_id;
              const successorId = recovery.kind === 'recovery-ready' ? recovery.successorRequestId : recovery.request.request_id;
              return (
                <button key={successorId} type="button" onClick={() => conv.selectFreshProjectRecovery(recovery)}>
                  {recovery.kind === 'managed-accepted' ? 'Observe' : 'Recover'} “{recovery.request.objective || 'Untitled Project request'}” · original {originalId}
                </button>
              );
            })}
          </section>
        )}
        {conv.recoverySelectionRequired && !imageOnlyRecovery && (
          <div role="alert">
            The original Project selection is not restored. Select a Project above before sending. After a reload, check the settings and reattach any images you need; only the draft text is restored.
          </div>
        )}
        {/* Desktop: workbench card */}
        <div className="new-conv-card desktop-only">
          {exactRecovery}
          {pendingExactRecoveryError}
          <ProductCreationRecoveryList
            rows={visibleRecoveryRows}
            busyRequestId={recoveryBusyRequestId}
            startOverBlocked={conv.activeCreationRequestId !== null || conv.savedSubmissionReadOnly || conv.creating}
            actionErrors={recoveryActionErrors}
            onAction={handleRecoveryAction}
            canLoadMore={recoveryNextCursor !== null}
            onLoadMore={() => void loadMoreRecoveryRows()}
          />
          <ConversationSettings
            savedSubmissionReadOnly={conv.savedSubmissionReadOnly}
            savedRequest={displayedSavedRequest}
            cwd={conv.cwd}
            setCwd={conv.setCwd}
            dirStatus={conv.dirStatus}
            onDirStatusChange={conv.setDirStatus}
            onGitStatusChange={conv.setIsGitDir}
            isGitDir={conv.hasManagedProject ? true : conv.isGitDir}
            projectWorkspace={conv.hasManagedProject}
            projectCheckoutPaths={conv.projectCheckoutPaths}
            workspace={conv.workspace}
            setWorkspace={conv.setWorkspace}
            workspaceDisabled={conv.creating}
            selectedModel={conv.selectedModel}
            setSelectedModel={conv.setSelectedModel}
            selectedEffort={conv.selectedEffort}
            setSelectedEffort={conv.setSelectedEffort}
            selectedAccessPlan={conv.selectedAccessPlan}
            setSelectedAccessPlan={conv.setSelectedAccessPlan}
            models={conv.models}
            showAllModels={conv.showAllModels}
            setShowAllModels={conv.setShowAllModels}
            error={imageOnlyRecovery && conv.error === conv.missingRootRecovery?.guidance ? null : conv.error}
            recentPaths={conv.recentManagementRootSuggestions.map((suggestion) => suggestion.path)}
            rootFreshness={null}
            languages={languages}
            selectedLanguage={conv.selectedLlmLanguage}
            setSelectedLanguage={conv.setSelectedLlmLanguage}
            languageError={languageError}
            languageDisabled={conv.creating}
          />

          {/* Main input — hidden until an LLM is configured */}
          {llmReady && (
            <div hidden={conv.savedSubmissionReadOnly}>
              {conv.isDragOver && <div className="input-drop-affordance">Drop files to attach</div>}
              <ImageAttachments images={conv.images} onRemove={conv.removeImage} disabled={!!conv.missingRootRecovery || conv.savedSubmissionReadOnly} />
              <div className="iac-container">{ir.dropdown}</div>
              {ir.skillArgumentHint && !ir.expansionError && (
                <div className="input-skill-hint" aria-live="polite">
                  <span className="input-skill-hint-text">{ir.skillArgumentHint}</span>
                </div>
              )}
              {ir.expansionError && (
                <div className="input-expansion-error" role="alert">
                  <span className="input-expansion-error-icon">x</span>
                  <span className="input-expansion-error-text">{ir.expansionError}</span>
                  <button className="input-expansion-error-dismiss" onClick={() => ir.setExpansionError(null)} title="Dismiss">x</button>
                </div>
              )}
              <NewConversationFileChips files={conv.files} onRemove={conv.removeFile} />
              {createStatusText && (
                <div className="new-conv-create-status" role="status" aria-live="polite">
                  <span className="new-conv-create-spinner" aria-hidden="true" />
                  <span>{createStatusText}</span>
                </div>
              )}
              <textarea
                ref={textareaRef}
                hidden={voice.replacesField}
                className="new-conv-textarea"
                placeholder={inputPlaceholder}
                rows={3}
                value={conv.draft}
                onChange={(e) => handleDraftChange(e.target.value)}
                onKeyDown={handleKeyDown}
                onPaste={handlePaste}
                onSelect={ir.onSelectionChange}
                onFocus={(e) => { inlineRefTextarea.current = e.currentTarget; }}
                disabled={conv.creating || !!conv.missingRootRecovery || conv.savedSubmissionReadOnly}
              />

              {!mobileComposer && voice.bar}
              <div className="new-conv-actions">
                <div className="new-conv-send-group">
                  <button className="icon-btn" onClick={() => fileInputRef.current?.click()} title="Attach image" disabled={conv.creating || !!conv.missingRootRecovery || conv.savedSubmissionReadOnly}>+</button>
                  {voice.button}
                  <button className="new-conv-send" onClick={handleSend} disabled={voice.active || !conv.canSend || !!ir.expansionError}>Send</button>
                </div>
              </div>
            </div>
          )}
        </div>

        {/* Mobile: keep existing layout */}
        <div className="new-conv-content mobile-only">
          {exactRecovery}
          {pendingExactRecoveryError}
          <ProductCreationRecoveryList
            rows={visibleRecoveryRows}
            busyRequestId={recoveryBusyRequestId}
            startOverBlocked={conv.activeCreationRequestId !== null || conv.savedSubmissionReadOnly || conv.creating}
            actionErrors={recoveryActionErrors}
            onAction={handleRecoveryAction}
            canLoadMore={recoveryNextCursor !== null}
            onLoadMore={() => void loadMoreRecoveryRows()}
          />
          <ConversationSettings
            savedSubmissionReadOnly={conv.savedSubmissionReadOnly}
            savedRequest={displayedSavedRequest}
            cwd={conv.cwd}
            setCwd={conv.setCwd}
            dirStatus={conv.dirStatus}
            onDirStatusChange={conv.setDirStatus}
            onGitStatusChange={conv.setIsGitDir}
            isGitDir={conv.hasManagedProject ? true : conv.isGitDir}
            projectWorkspace={conv.hasManagedProject}
            projectCheckoutPaths={conv.projectCheckoutPaths}
            workspace={conv.workspace}
            setWorkspace={conv.setWorkspace}
            workspaceDisabled={conv.creating}
            selectedModel={conv.selectedModel}
            setSelectedModel={conv.setSelectedModel}
            selectedEffort={conv.selectedEffort}
            setSelectedEffort={conv.setSelectedEffort}
            selectedAccessPlan={conv.selectedAccessPlan}
            setSelectedAccessPlan={conv.setSelectedAccessPlan}
            models={conv.models}
            showAllModels={conv.showAllModels}
            setShowAllModels={conv.setShowAllModels}
            error={imageOnlyRecovery && conv.error === conv.missingRootRecovery?.guidance ? null : conv.error}
            recentPaths={conv.recentManagementRootSuggestions.map((suggestion) => suggestion.path)}
            rootFreshness={null}
            languages={languages}
            selectedLanguage={conv.selectedLlmLanguage}
            setSelectedLanguage={conv.setSelectedLlmLanguage}
            languageError={languageError}
            languageDisabled={conv.creating}
          />
        </div>
      </main>

      {/* Global terminal — singleton WorkScope::Global session,
          survives navigation and conversation lifecycles. The divider is
          always rendered on desktop so the user has an affordance to
          expand; TerminalPanel itself only mounts on first expand
          (see `everExpanded` above). Mobile renders nothing — no PTY,
          no WebSocket, no xterm bundle fetch. */}
      {isDesktop && (
        <>
          <PaneDivider
            orientation="horizontal"
            title="Drag to resize • Double-click to collapse/expand"
            onPointerDown={(e) => {
              setEverExpanded(true);
              terminalPane.startDrag(e, 'y', true);
            }}
            onDoubleClick={() => {
              if (terminalPane.collapsed) {
                setEverExpanded(true);
                terminalPane.expandFromCollapsed();
              } else {
                terminalPane.setCollapsed(true);
              }
            }}
          />
          {/* Pre-mount discoverability: until the pane is first expanded only
              the thin divider renders, which is easy to miss. Show a visible,
              clickable strip labelling the home terminal. Clicking it (not a
              passive visit) is what mounts TerminalPanel — so the lazy xterm
              chunk + WebSocket are still deferred until the user opts in. */}
          {!everExpanded && (
            <button
              type="button"
              className="global-terminal-reveal"
              onClick={() => {
                setEverExpanded(true);
                terminalPane.expandFromCollapsed();
              }}
              title="Open the home terminal"
              style={{ height: GLOBAL_TERMINAL_COLLAPSED_PX }}
            >
              <span className="global-terminal-reveal-glyph">❯_</span>
              <span className="global-terminal-reveal-label">Terminal</span>
              <span className="global-terminal-reveal-hint">click to open</span>
            </button>
          )}
          {everExpanded && (
            <Suspense fallback={null}>
              <TerminalPanel
                scope={{ kind: 'global' }}
                height={terminalPane.collapsed ? GLOBAL_TERMINAL_COLLAPSED_PX : terminalPane.size}
                collapsed={terminalPane.collapsed}
                onExpand={() => {
                  setEverExpanded(true);
                  terminalPane.expandFromCollapsed();
                }}
                onCollapse={() => terminalPane.setCollapsed(true)}
              />
            </Suspense>
          )}
        </>
      )}

      {/* Mobile: bottom-anchored input — hidden until an LLM is configured */}
      {llmReady && (
        <div className="new-conv-bottom-input mobile-only" hidden={conv.savedSubmissionReadOnly}>
          <ImageAttachments images={conv.images} onRemove={conv.removeImage} disabled={!!conv.missingRootRecovery || conv.savedSubmissionReadOnly} />
          <div className="iac-container">{ir.dropdown}</div>
          {ir.skillArgumentHint && !ir.expansionError && (
            <div className="input-skill-hint" aria-live="polite">
              <span className="input-skill-hint-text">{ir.skillArgumentHint}</span>
            </div>
          )}
          {ir.expansionError && (
            <div className="input-expansion-error" role="alert">
              <span className="input-expansion-error-icon">x</span>
              <span className="input-expansion-error-text">{ir.expansionError}</span>
              <button className="input-expansion-error-dismiss" onClick={() => ir.setExpansionError(null)} title="Dismiss">x</button>
            </div>
          )}
          <NewConversationFileChips files={conv.files} onRemove={conv.removeFile} />
          {createStatusText && (
            <div className="new-conv-create-status new-conv-create-status--mobile" role="status" aria-live="polite">
              <span className="new-conv-create-spinner" aria-hidden="true" />
              <span>{createStatusText}</span>
            </div>
          )}
          <textarea
            ref={mobileRef}
            hidden={voice.replacesField}
            className="new-conv-textarea-mobile"
            placeholder={inputPlaceholder}
            rows={2}
            value={conv.draft}
            onChange={(e) => handleDraftChange(e.target.value)}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            onSelect={ir.onSelectionChange}
            onFocus={(e) => { inlineRefTextarea.current = e.currentTarget; }}
            disabled={conv.creating || !!conv.missingRootRecovery || conv.savedSubmissionReadOnly}
          />
          {mobileComposer && voice.bar}
          <div className="new-conv-input-row">
            <div className="new-conv-input-left">
              <button className="icon-btn" onClick={() => fileInputRef.current?.click()} title="Attach image" disabled={conv.creating || !!conv.missingRootRecovery || conv.savedSubmissionReadOnly}>+</button>
              {voice.button}
            </div>
            <button className="new-conv-send" onClick={handleSend} disabled={voice.active || !conv.canSend || !!ir.expansionError}>Send</button>
          </div>
        </div>
      )}
    </div>
  );
}
