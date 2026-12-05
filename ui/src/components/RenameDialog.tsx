import { useState, useEffect, useId, useRef } from 'react';
import { useRegisterFocusScope } from '../hooks/useFocusScope';
import { SelectionDialog } from './SelectionDialog';

interface RenameDialogProps {
  visible: boolean;
  currentName: string;
  onRename: (newName: string) => void | Promise<void>;
  onGenerate?: () => Promise<void>;
  onCancel: () => void;
  error: string | undefined;
  normalizeInput?: (value: string) => string;
  isValidName?: (value: string) => boolean;
  helpText?: string;
  maxLength?: number;
}

export function RenameDialog({
  visible,
  currentName,
  onRename,
  onGenerate,
  onCancel,
  error,
  normalizeInput = (value) => value.toLowerCase().replace(/[^a-z0-9-]/g, '-'),
  isValidName = (value) => /^[a-z0-9-]+$/.test(value),
  helpText = 'Use lowercase letters, numbers, and hyphens only',
  maxLength,
}: RenameDialogProps) {
  const [name, setName] = useState(currentName);
  const [generating, setGenerating] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const formId = useId();
  useRegisterFocusScope(visible ? 'rename-conversation' : null);

  useEffect(() => {
    if (visible) {
      setName(currentName);
      setGenerating(false);
      inputRef.current?.select();
    }
  }, [visible, currentName]);

  const trimmedName = name.trim();
  const isValid = trimmedName.length > 0 && isValidName(trimmedName);
  const canSubmit = !generating && isValid && trimmedName !== currentName;
  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!canSubmit) return;
    setGenerating(true);
    try {
      await onRename(trimmedName);
    } finally {
      setGenerating(false);
    }
  };

  const handleGenerate = async () => {
    if (!onGenerate || generating) return;
    setGenerating(true);
    try {
      await onGenerate();
    } catch {
      // Caller owns the displayed error via the existing `error` prop.
    } finally {
      setGenerating(false);
    }
  };

  if (!visible) return null;

  return (
    <SelectionDialog
      title="Rename Conversation"
      className="selection-dialog--compact rename-dialog"
      onClose={onCancel}
      dismissible={!generating}
      ariaBusy={generating}
      footer={<>
        <button type="button" className="selection-dialog__cancel" onClick={onCancel} disabled={generating}>
          Cancel
        </button>
        <button type="submit" form={formId} className="selection-dialog__apply" disabled={!canSubmit}>
          Rename
        </button>
      </>}
    >
      <form id={formId} onSubmit={handleSubmit}>
        <input
          ref={inputRef}
          type="text"
          value={name}
          onChange={(e) => setName(normalizeInput(e.target.value))}
          placeholder="conversation-name"
          aria-label="Conversation title"
          className="rename-input"
          data-selection-dialog-autofocus
          disabled={generating}
          maxLength={maxLength}
        />
        {error && <p className="error-text" role="alert">{error}</p>}
        {!isValid && trimmedName && (
          <p className="help-text">{helpText}</p>
        )}
        {onGenerate && (
          <button
            type="button"
            className="btn-secondary rename-generate-btn"
            onClick={() => void handleGenerate()}
            disabled={generating}
            aria-busy={generating}
          >
            {generating ? 'Generating…' : 'Generate with AI'}
          </button>
        )}
      </form>
    </SelectionDialog>
  );
}
