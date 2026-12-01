import { useState, useEffect, useRef } from 'react';
import { useNavigate } from 'react-router-dom';
import { api, type TaskEntry } from '../api';
import { useConversationSnapshot } from '../conversation';
import { prefillNewConversation, readNewConversationDraft, repositoryDirectory } from '../newConversationDraft';
import { activeProductCreationRequestId } from '../productCreationStore';
import { ConfirmDialog } from './ConfirmDialog';
import './TaskViewer.css';

interface TaskViewerProps {
  task: TaskEntry;
  tasksDir?: string | null;
  /** Slug of the conversation the user is currently viewing. TaskViewer reads
   *  the live conversation row from the store for its directory. */
  activeSlug: string;
  readOnly?: boolean;
  onBack: () => void;
}

const STATUS_CLASS: Record<string, string> = {
  'in-progress': 'task-viewer-status-in-progress',
  'ready': 'task-viewer-status-ready',
  'blocked': 'task-viewer-status-blocked',
  'brainstorming': 'task-viewer-status-brainstorming',
  'done': 'task-viewer-status-done',
  'wont-do': 'task-viewer-status-wont-do',
};

const STILL_CREATING = 'A conversation is still being created from New in this tab. Finish or discard it first.';
const TERMINAL_STATUSES = new Set(['done', 'wont-do']);


export function TaskViewer({ task, tasksDir, activeSlug, readOnly = false, onBack }: TaskViewerProps) {
  const navigate = useNavigate();
  // Read the parent conversation live from the store rather than receiving a
  // snapshot threaded through props — the store is the single source of truth
  // (task 08684) so cwd/model/id never go stale here.
  const parentConversation = useConversationSnapshot(activeSlug);
  const [content, setContent] = useState<string | null>(null);
  const [rawContent, setRawContent] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [confirmReplace, setConfirmReplace] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const [seedError, setSeedError] = useState<string | null>(null);

  // Prefer the path the backend already resolved (REQ-TASK-PANEL-START); fall
  // back to reconstructing it from id+priority+status+slug for older API
  // responses that may not include the field.
  const filename = `${task.id}-${task.priority}-${task.status}--${task.slug}.md`;
  const filePath = task.path || (tasksDir ? `${tasksDir}/${filename}` : filename);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setContent(null);
    setRawContent(null);

    fetch(`/api/files/read?path=${encodeURIComponent(filePath)}`)
      .then(async (resp) => {
        if (!resp.ok) {
          const err = await resp.json().catch(() => ({ error: 'Unknown error' }));
          throw new Error(err.error || 'Failed to read file');
        }
        return resp.json();
      })
      .then((data) => {
        if (!cancelled) {
          if (data.kind && data.kind !== 'text') {
            throw new Error('Task file is not text');
          }
          setRawContent(data.content);
          setContent(stripFrontmatter(data.content));
          setLoading(false);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(err.message);
          setLoading(false);
        }
      });

    return () => { cancelled = true; };
  }, [filePath]);

  const isTerminal = TERMINAL_STATUSES.has(task.status);
  // The button needs the task body to build the prompt. We can show it as soon
  // as content is loaded; until then it's disabled with a loading hint.
  const canStartWork = !readOnly && !isTerminal && parentConversation !== null && !parentConversation.archived && !parentConversation.parent_conversation_id;

  const draftRefusal = (): 'creating' | 'draft' | null => {
    if (activeProductCreationRequestId()) return 'creating';
    const existing = readNewConversationDraft();
    return existing.trim() && rawContent !== null && existing !== buildTaskPrompt(task, rawContent) ? 'draft' : null;
  };

  const openNewConversation = async (replaceDraft: string | null) => {
    if (!parentConversation || rawContent === null || opening) return;
    setConfirmReplace(null);
    setOpening(true);
    const cwd = await repositoryDirectory(parentConversation, api.validateCwd);
    if (!mounted.current) return;
    setOpening(false);
    // The draft may have changed in another tab while the directory was checked.
    const refusal = draftRefusal();
    if (refusal === 'creating') {
      setSeedError(STILL_CREATING);
    } else if (refusal === 'draft' && readNewConversationDraft() !== replaceDraft) {
      setConfirmReplace(readNewConversationDraft());
    } else if (!prefillNewConversation(buildTaskPrompt(task, rawContent), cwd)) {
      setSeedError('Could not save the draft in this browser, so nothing was changed.');
    } else {
      navigate('/new');
    }
  };

  const handleStartWork = () => {
    setSeedError(null);
    const refusal = draftRefusal();
    if (refusal === 'creating') setSeedError(STILL_CREATING);
    else if (refusal === 'draft') setConfirmReplace(readNewConversationDraft());
    else void openNewConversation(null);
  };

  return (
    <div className="task-viewer">
      <div className="task-viewer-header">
        <button className="task-viewer-back" onClick={onBack}>
          &larr; Back
        </button>
        <span className="task-viewer-name">{task.id}</span>
        {canStartWork && (
          <button
            className="task-viewer-start-work"
            onClick={handleStartWork}
            disabled={rawContent === null || opening}
            title={
              rawContent === null
                ? 'Loading task content...'
                : 'Open New conversation with this task filled in'
            }
          >
            {opening ? 'Opening...' : 'Start working'}
          </button>
        )}
      </div>
      {seedError && (
        <div className="task-viewer-seed-error">{seedError}</div>
      )}

      <ConfirmDialog
        visible={confirmReplace !== null}
        title="Replace unsent draft?"
        message="New conversation already holds an unsent draft. Starting this task replaces it."
        confirmText="Replace draft"
        danger
        onConfirm={() => void openNewConversation(confirmReplace)}
        onCancel={() => setConfirmReplace(null)}
      />

      <div className="task-viewer-body">
        {/* Details section */}
        <div className="task-viewer-section">
          <div className="task-viewer-section-title">Details</div>
          <div className="task-viewer-detail-row">
            <span className="task-viewer-detail-label">Status</span>
            <span className={`task-viewer-detail-value ${STATUS_CLASS[task.status] || ''}`}>
              {task.status}
            </span>
          </div>
          <div className="task-viewer-detail-row">
            <span className="task-viewer-detail-label">Priority</span>
            <span className="task-viewer-detail-value">{task.priority}</span>
          </div>
          <div className="task-viewer-detail-row">
            <span className="task-viewer-detail-label">Slug</span>
            <span className="task-viewer-detail-value">{task.slug}</span>
          </div>
          <div className="task-viewer-detail-row">
            <span className="task-viewer-detail-label">File</span>
            <span className="task-viewer-detail-value">{filename}</span>
          </div>
          {task.conversation_slug && (
            <div className="task-viewer-detail-row">
              <span className="task-viewer-detail-label">Conversation</span>
              <button
                className="task-viewer-conv-link"
                onClick={() => navigate(`/c/${task.conversation_slug}`)}
              >
                Go to conversation &rarr;
              </button>
            </div>
          )}
        </div>

        {/* Content section */}
        <div className="task-viewer-section">
          <div className="task-viewer-section-title">Content</div>
          {loading && (
            <div className="task-viewer-content task-viewer-content-loading">Loading...</div>
          )}
          {error && (
            <div className="task-viewer-content task-viewer-content-error">{error}</div>
          )}
          {content !== null && !loading && (
            <div className="task-viewer-content">{content}</div>
          )}
        </div>
      </div>
    </div>
  );
}

/** Strip YAML frontmatter (--- delimited block at the top) from file content */
function stripFrontmatter(content: string): string {
  const lines = content.split('\n');
  if (lines[0]?.trim() !== '---') return content;
  const endIdx = lines.indexOf('---', 1);
  if (endIdx === -1) return content;
  return lines.slice(endIdx + 1).join('\n').trim();
}

/** Build the prompt the user will see in New conversation's input. The body is the full task markdown including frontmatter — we
 *  hand the LLM the same view a developer would see when opening the file. */
function buildTaskPrompt(task: TaskEntry, body: string): string {
  return `I want to work on task ${task.id}.

Here's the task:

---
${body.trim()}
---

Please read the scope carefully and start executing. Ask before doing anything destructive (commits, force pushes, deleting files outside the task's stated scope). If the scope is unclear in any way, stop and ask for clarification before writing code.`;
}
