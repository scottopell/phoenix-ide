/**
 * QuestionPanel Component
 *
 * Renders when the conversation is in `awaiting_user_response` state.
 * Step-by-step wizard showing one question at a time with full keyboard
 * navigation (arrow keys, space, enter, tab, escape).
 *
 * Where answers and dismissals go is the caller's `actions`: a conversation's
 * blocking wait (`blockingQuestionActions`) or an open Ember question.
 */

import { useState, useCallback, useEffect, useLayoutEffect, useRef } from 'react';
import type { QuestionAnnotations, UserQuestion } from '../api';
import {
  ArrowLeft,
  ArrowRight,
  Check,
  ChevronDown,
  ChevronRight,
} from 'lucide-react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { ConfirmDialog } from './ConfirmDialog';
import { useRegisterFocusScope } from '../hooks/useFocusScope';
import { formatShortcut } from '../utils';
import type { QuestionPanelActions } from './questionPanelActions';
import {
  CONVERSATION_MARKDOWN_COMPONENTS,
  CONVERSATION_MARKDOWN_URL_TRANSFORM,
  remarkConversationTranscriptLinks,
} from './conversationMarkdownImages';
import { useScopedFootnoteProps } from '../utils/footnoteScope';
import './QuestionPanel.css';

const QUESTION_REMARK_PLUGINS = [remarkGfm, remarkConversationTranscriptLinks];

export interface QuestionPanelProps {
  questions: UserQuestion[];
  actions: QuestionPanelActions;
  showToast: (message: string, duration?: number) => void;
  /** Called after a successful respond/dismiss POST. The parent uses this to
   *  optimistically advance the local phase out of awaiting_user_response so
   *  the wizard dismisses immediately, instead of waiting for the SSE state
   *  echo (which can lag or be missed entirely on a flaky connection). The
   *  authoritative server-side phase change arrives via sse_state_change and
   *  reconciles. Mirrors handleSend in ConversationPage.tsx. */
  onAnswered: () => void;
  onDismissed: () => void;
  readOnly?: boolean;
  active?: boolean;
}

const OTHER_SENTINEL = '__other__';

function hasPreviewOptions(q: UserQuestion): boolean {
  return !q.multiSelect && q.options.some((o) => o.preview);
}

/** Total number of focusable options for a question (predefined + Other) */
function optionCount(q: UserQuestion): number {
  return q.options.length + 1; // +1 for "Other"
}

export function QuestionPanel({
  questions,
  actions,
  showToast,
  onAnswered,
  onDismissed,
  readOnly = false,
  active = true,
}: QuestionPanelProps) {
  useRegisterFocusScope(active ? 'question-panel' : null);

  // --- Wizard step state ---
  const [currentStep, setCurrentStep] = useState(0);
  const [focusedIndex, setFocusedIndex] = useState(0);

  // --- Existing answer state ---
  const [answers, setAnswers] = useState<Record<string, string>>(() => {
    if (readOnly) return {};
    const initial: Record<string, string> = {};
    for (const q of questions) {
      if (!q.multiSelect && hasPreviewOptions(q) && q.options.length > 0) {
        initial[q.question] = q.options[0]!.label;
      }
    }
    return initial;
  });
  const [otherTexts, setOtherTexts] = useState<Record<string, string>>({});
  const [annotations, setAnnotations] = useState<
    QuestionAnnotations
  >({});
  const [submitting, setSubmitting] = useState(false);
  const [focusedPreviews, setFocusedPreviews] = useState<
    Record<string, string>
  >({});
  const [expandedNotes, setExpandedNotes] = useState<Record<string, boolean>>(
    {}
  );
  const [feedback, setFeedback] = useState<{
    message: string;
    isError: boolean;
  } | null>(null);
  const [showConfirmDismiss, setShowConfirmDismiss] = useState(false);
  useEffect(() => {
    if (!active) setShowConfirmDismiss(false);
  }, [active]);
  const confirmDismissVisibleRef = useRef(showConfirmDismiss);
  useLayoutEffect(() => {
    confirmDismissVisibleRef.current = showConfirmDismiss;
  }, [showConfirmDismiss]);
  const [multiSelections, setMultiSelections] = useState<
    Record<string, Set<string>>
  >({});

  const otherInputRef = useRef<HTMLTextAreaElement>(null);
  const mountedRef = useRef(false);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const currentQuestion = questions[currentStep];
  const isLastStep = currentStep === questions.length - 1;
  const isFirstStep = currentStep === 0;
  const totalSteps = questions.length;

  // --- Answer callbacks ---
  const setAnswer = useCallback(
    (questionText: string, value: string) => {
      setAnswers((prev) => ({ ...prev, [questionText]: value }));
      setFeedback(null);
    },
    []
  );

  const setOtherText = useCallback((questionText: string, value: string) => {
    setOtherTexts((prev) => ({ ...prev, [questionText]: value }));
  }, []);

  const toggleMultiSelect = useCallback(
    (questionText: string, label: string) => {
      setMultiSelections((prev) => {
        const current = new Set(prev[questionText] ?? []);
        if (current.has(label)) {
          current.delete(label);
        } else {
          current.add(label);
        }
        return { ...prev, [questionText]: current };
      });
      setFeedback(null);
    },
    []
  );

  const toggleNotes = useCallback((questionText: string) => {
    setExpandedNotes((prev) => ({
      ...prev,
      [questionText]: !prev[questionText],
    }));
  }, []);

  const setNotes = useCallback((questionText: string, notes: string) => {
    setAnnotations((prev) => {
      const next = { ...prev[questionText] };
      if (notes) {
        next.notes = notes;
      } else {
        delete next.notes;
      }
      return { ...prev, [questionText]: next };
    });
  }, []);

  // --- allAnswered check ---
  const allAnswered = questions.every((q) => {
    if (q.multiSelect) {
      const sel = multiSelections[q.question];
      if (!sel || sel.size === 0) {
        return (
          answers[q.question] === OTHER_SENTINEL &&
          (otherTexts[q.question] ?? '').trim().length > 0
        );
      }
      if (sel.has(OTHER_SENTINEL)) {
        return (otherTexts[q.question] ?? '').trim().length > 0;
      }
      return true;
    }
    const answer = answers[q.question];
    if (!answer) return false;
    if (answer === OTHER_SENTINEL) {
      return (otherTexts[q.question] ?? '').trim().length > 0;
    }
    return true;
  });

  // --- Build answer map & annotations ---
  const buildAnswerMap = useCallback((): Record<string, string> => {
    const result: Record<string, string> = {};
    for (const q of questions) {
      if (q.multiSelect) {
        const sel = multiSelections[q.question] ?? new Set();
        const labels = Array.from(sel).filter((l) => l !== OTHER_SENTINEL);
        if (sel.has(OTHER_SENTINEL) && (otherTexts[q.question] ?? '').trim()) {
          labels.push(otherTexts[q.question]!.trim());
        }
        result[q.question] = labels.join(', ');
      } else {
        const answer = answers[q.question];
        if (answer === OTHER_SENTINEL) {
          result[q.question] = (otherTexts[q.question] ?? '').trim();
        } else {
          result[q.question] = answer ?? '';
        }
      }
    }
    return result;
  }, [questions, answers, otherTexts, multiSelections]);

  const buildAnnotations = useCallback(():
    | QuestionAnnotations
    | undefined => {
    const result: QuestionAnnotations = {};
    let hasAny = false;

    for (const q of questions) {
      const notes = annotations[q.question]?.notes;
      let preview: string | undefined;
      let selectedOptions: string[];
      let customAnswer: string | undefined;

      if (q.multiSelect) {
        const sel = multiSelections[q.question] ?? new Set();
        selectedOptions = Array.from(sel).filter((l) => l !== OTHER_SENTINEL);
        const trimmedOther = sel.has(OTHER_SENTINEL)
          ? (otherTexts[q.question] ?? '').trim()
          : '';
        if (trimmedOther) {
          customAnswer = trimmedOther;
        }
      } else {
        const selectedLabel = answers[q.question];
        if (selectedLabel === OTHER_SENTINEL) {
          selectedOptions = [];
          const trimmedOther = (otherTexts[q.question] ?? '').trim();
          if (trimmedOther) {
            customAnswer = trimmedOther;
          }
        } else if (selectedLabel) {
          selectedOptions = [selectedLabel];
          const opt = q.options.find((o) => o.label === selectedLabel);
          if (opt?.preview) {
            preview = opt.preview;
          }
        } else {
          selectedOptions = [];
        }
      }

      result[q.question] = {
        selected_options: selectedOptions,
        ...(customAnswer ? { custom_answer: customAnswer } : {}),
        ...(notes ? { notes } : {}),
        ...(preview ? { preview } : {}),
      };
      hasAny = true;
    }

    return hasAny ? result : undefined;
  }, [questions, answers, multiSelections, otherTexts, annotations]);

  // --- Submit / Dismiss ---
  const handleSubmit = useCallback(async () => {
    if (readOnly || !allAnswered || submitting) return;
    setSubmitting(true);
    setFeedback(null);
    try {
      await actions.submitAnswers(buildAnswerMap(), buildAnnotations());
      if (mountedRef.current) {
        onAnswered();
        showToast('Response sent', 3000);
      }
    } catch (err) {
      const msg =
        err instanceof Error ? err.message : 'Failed to submit response';
      setFeedback({ message: msg, isError: true });
    } finally {
      setSubmitting(false);
    }
  }, [
    readOnly,
    allAnswered,
    submitting,
    actions,
    buildAnswerMap,
    buildAnnotations,
    onAnswered,
    showToast,
  ]);

  const handleDismissClick = useCallback(() => {
    if (readOnly || submitting) return;
    setShowConfirmDismiss(true);
  }, [readOnly, submitting]);

  const handleConfirmDismiss = useCallback(async () => {
    setShowConfirmDismiss(false);
    if (readOnly || submitting) return;
    setSubmitting(true);
    setFeedback(null);
    try {
      await actions.dismiss();
      if (mountedRef.current) {
        onDismissed();
        showToast(actions.dismissedMessage, 3000);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Failed to dismiss';
      setFeedback({ message: msg, isError: true });
    } finally {
      setSubmitting(false);
    }
  }, [readOnly, submitting, actions, onDismissed, showToast]);

  // --- Navigation ---
  const goToStep = useCallback(
    (step: number) => {
      if (step < 0 || step >= totalSteps) return;
      const targetQ = questions[step];
      if (!targetQ) return;
      // Determine initial focus: previously selected option, or first option
      let initialFocus = 0;
      const ans = answers[targetQ.question];
      if (ans) {
        if (ans === OTHER_SENTINEL) {
          initialFocus = targetQ.options.length; // "Other" is last
        } else {
          const idx = targetQ.options.findIndex((o) => o.label === ans);
          if (idx >= 0) initialFocus = idx;
        }
      } else if (targetQ.multiSelect) {
        const sel = multiSelections[targetQ.question];
        if (sel && sel.size > 0) {
          // Focus the first selected option
          const firstSelected = targetQ.options.findIndex((o) =>
            sel.has(o.label)
          );
          if (firstSelected >= 0) initialFocus = firstSelected;
        }
      }
      setCurrentStep(step);
      setFocusedIndex(initialFocus);
    },
    [totalSteps, questions, answers, multiSelections]
  );

  const goNext = useCallback(() => {
    if (!isLastStep) {
      goToStep(currentStep + 1);
    }
  }, [isLastStep, currentStep, goToStep]);

  const goBack = useCallback(() => {
    if (!isFirstStep) {
      goToStep(currentStep - 1);
    }
  }, [isFirstStep, currentStep, goToStep]);

  const panelRef = useRef<HTMLDivElement>(null);

  const hasCurrentQuestion = currentQuestion !== undefined;
  const focusedStepRef = useRef(currentStep);
  useEffect(() => {
    const stepChanged = focusedStepRef.current !== currentStep;
    focusedStepRef.current = currentStep;
    if (!active || !hasCurrentQuestion) return;
    const frame = requestAnimationFrame(() => {
      if (!confirmDismissVisibleRef.current) panelRef.current?.focus({ preventScroll: !stepChanged });
    });
    return () => cancelAnimationFrame(frame);
  }, [active, currentStep, hasCurrentQuestion]);

  // --- Update focused preview when focusedIndex changes ---
  useEffect(() => {
    if (!currentQuestion) return;
    const isPreviewMode = hasPreviewOptions(currentQuestion);
    if (!isPreviewMode) return;

    if (focusedIndex < currentQuestion.options.length) {
      const opt = currentQuestion.options[focusedIndex];
      if (opt?.preview) {
        setFocusedPreviews((prev) => ({
          ...prev,
          [currentQuestion.question]: opt.preview!,
        }));
      }
    }
  }, [focusedIndex, currentStep, currentQuestion]);

  // --- Select/toggle the focused option ---
  const selectFocusedOption = useCallback(() => {
    if (!currentQuestion) return;
    const isOther = focusedIndex >= currentQuestion.options.length;

    if (isOther) {
      if (currentQuestion.multiSelect) {
        toggleMultiSelect(currentQuestion.question, OTHER_SENTINEL);
        // Focus the text input
        setTimeout(() => otherInputRef.current?.focus(), 0);
      } else {
        setAnswer(currentQuestion.question, OTHER_SENTINEL);
        setTimeout(() => otherInputRef.current?.focus(), 0);
      }
    } else {
      const opt = currentQuestion.options[focusedIndex];
      if (!opt) return;
      if (currentQuestion.multiSelect) {
        toggleMultiSelect(currentQuestion.question, opt.label);
      } else {
        setAnswer(currentQuestion.question, opt.label);
      }
    }
  }, [currentQuestion, focusedIndex, toggleMultiSelect, setAnswer]);

  // Per-question answered check (used by keyboard handler + breadcrumbs)
  const isQuestionAnswered = useCallback(
    (q: UserQuestion): boolean => {
      if (q.multiSelect) {
        const sel = multiSelections[q.question];
        if (!sel || sel.size === 0) {
          return (
            answers[q.question] === OTHER_SENTINEL &&
            (otherTexts[q.question] ?? '').trim().length > 0
          );
        }
        if (sel.has(OTHER_SENTINEL)) {
          return (otherTexts[q.question] ?? '').trim().length > 0;
        }
        return true;
      }
      const answer = answers[q.question];
      if (!answer) return false;
      if (answer === OTHER_SENTINEL) {
        return (otherTexts[q.question] ?? '').trim().length > 0;
      }
      return true;
    },
    [answers, otherTexts, multiSelections]
  );

  // --- Keyboard handler (component-level, not document) ---
  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLDivElement>) => {
      if (!active || readOnly) return;
      if (!currentQuestion) return;

      // If confirm dialog is open, don't handle
      if (showConfirmDismiss) return;

      const isInInput =
        e.target instanceof HTMLInputElement ||
        e.target instanceof HTMLTextAreaElement;

      // Always handle Ctrl/Cmd+Enter for submit, even in text inputs
      if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
        e.preventDefault();
        e.stopPropagation();
        handleSubmit();
        return;
      }

      // Always handle Escape, with context-dependent behavior
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        if (isInInput) {
          // Blur the notes textarea or other input
          (e.target as HTMLElement).blur();
          // Re-focus the panel so keyboard nav continues
          panelRef.current?.focus();
        } else {
          setShowConfirmDismiss(true);
        }
        return;
      }

      // Textareas keep Enter for newlines. Submission remains available through
      // the Submit button or the explicit Ctrl/Cmd+Enter shortcut above.
      if (isInInput) return;

      const count = optionCount(currentQuestion);
      const isMulti = currentQuestion.multiSelect;

      switch (e.key) {
        case 'ArrowDown': {
          e.preventDefault();
          e.stopPropagation();
          setFocusedIndex((prev) => Math.min(prev + 1, count - 1));
          break;
        }
        case 'ArrowUp': {
          e.preventDefault();
          e.stopPropagation();
          setFocusedIndex((prev) => Math.max(prev - 1, 0));
          break;
        }
        case ' ': {
          // Space: select/toggle focused option. Never auto-advances.
          e.preventDefault();
          e.stopPropagation();
          selectFocusedOption();
          break;
        }
        case 'Enter': {
          e.preventDefault();
          e.stopPropagation();

          if (isMulti) {
            // Multi-select: Enter toggles, no auto-advance
            selectFocusedOption();
          } else {
            // Single-select: Enter selects. The user advances explicitly with
            // Next, matching pointer selection behavior. On the final question,
            // submission remains explicit through Submit or Ctrl/Cmd+Enter.
            selectFocusedOption();
          }
          break;
        }
        case 'Tab': {
          e.preventDefault();
          e.stopPropagation();
          if (e.shiftKey) {
            goBack();
          } else {
            goNext();
          }
          break;
        }
        case 'n': {
          // Toggle notes panel (preview questions only, not when Other is selected)
          if (
            hasPreviewOptions(currentQuestion) &&
            answers[currentQuestion.question] !== OTHER_SENTINEL
          ) {
            e.preventDefault();
            e.stopPropagation();
            toggleNotes(currentQuestion.question);
            // If opening notes, focus the textarea after render
            if (!expandedNotes[currentQuestion.question]) {
              setTimeout(() => {
                const textarea = panelRef.current?.querySelector(
                  '.question-notes textarea'
                ) as HTMLTextAreaElement | null;
                textarea?.focus();
              }, 0);
            }
          }
          break;
        }
        default:
          // Don't consume keys we don't handle -- let them bubble
          return;
      }
    },
    [
      active,
      currentQuestion,
      showConfirmDismiss,
      expandedNotes,
      answers,
      handleSubmit,
      selectFocusedOption,
      goNext,
      goBack,
      readOnly,
      toggleNotes,
    ]
  );

  if (!currentQuestion) return null;

  return (
    <div
      className="question-panel"
      ref={panelRef}
      tabIndex={0}
      onKeyDown={handleKeyDown}
    >
      {/* Breadcrumb navigation: each question's header as a clickable tab */}
      {totalSteps > 1 && (
        <div className="question-breadcrumbs">
          <span className="question-step-counter" aria-label="Question progress">
            {currentStep + 1} of {totalSteps}
          </span>
          {questions.map((q, i) => {
            const isCurrent = i === currentStep;
            const answered = isQuestionAnswered(q);
            return (
              <span key={q.question} className="question-breadcrumb-item">
                {i > 0 && (
                  <ChevronRight
                    size={12}
                    className="question-breadcrumb-separator"
                  />
                )}
                <button
                  className={`question-breadcrumb${isCurrent ? ' current' : ''}${answered && !isCurrent ? ' answered' : ''}${!answered && !isCurrent ? ' unanswered' : ''}`}
                  onClick={() => goToStep(i)}
                  disabled={submitting}
                  title={isCurrent ? q.question : `Go to question ${i + 1}: ${q.header}`}
                >
                  {answered && !isCurrent && (
                    <Check size={12} className="question-breadcrumb-check" />
                  )}
                  {q.header}
                </button>
              </span>
            );
          })}
        </div>
      )}

      <div className="question-wizard-content">
        <QuestionItem
          key={currentQuestion.question}
          question={currentQuestion}
          answer={answers[currentQuestion.question]}
          otherText={otherTexts[currentQuestion.question] ?? ''}
          multiSelected={multiSelections[currentQuestion.question] ?? new Set()}
          focusedPreview={focusedPreviews[currentQuestion.question]}
          notesExpanded={expandedNotes[currentQuestion.question] ?? false}
          notesText={annotations[currentQuestion.question]?.notes ?? ''}
          focusedIndex={focusedIndex}
          otherInputRef={otherInputRef}
          readOnly={readOnly}
          onSelect={readOnly ? () => {} : setAnswer}
          onOtherText={readOnly ? () => {} : setOtherText}
          onMultiToggle={readOnly ? () => {} : toggleMultiSelect}
          onFocusPreview={(questionText, preview) =>
            setFocusedPreviews((prev) => ({
              ...prev,
              [questionText]: preview,
            }))
          }
          onToggleNotes={readOnly ? () => {} : toggleNotes}
          onSetNotes={readOnly ? () => {} : setNotes}
          onFocusIndex={setFocusedIndex}
        />
      </div>

      <div className="question-actions">
        {!readOnly && (
          <button
            className="question-btn question-btn--dismiss-small"
            onClick={handleDismissClick}
            disabled={submitting}
            title="Dismiss questions without sending an answer"
          >
            Dismiss
          </button>
        )}

        <ConfirmDialog
          visible={active && showConfirmDismiss}
          title="Dismiss structured questions?"
          message={actions.dismissConfirmMessage}
          confirmText="Dismiss"
          cancelText="Cancel"
          danger
          onConfirm={handleConfirmDismiss}
          onCancel={() => setShowConfirmDismiss(false)}
        />

        <div className="question-actions-right">
          {feedback && (
            <span
              className={`question-feedback${feedback.isError ? ' question-feedback--error' : ''}`}
            >
              {feedback.message}
            </span>
          )}
          {totalSteps > 1 && (
            <button
              className="question-btn question-btn--nav"
              onClick={goBack}
              disabled={isFirstStep || submitting}
              title={formatShortcut('Shift+Tab for previous')}
            >
              <ArrowLeft size={16} />
              Back
            </button>
          )}
          {totalSteps > 1 && readOnly ? (
            <button
              className="question-btn question-btn--next"
              onClick={goNext}
              disabled={isLastStep || submitting}
              title={formatShortcut('Tab for next')}
            >
              Next
              <ArrowRight size={16} />
            </button>
          ) : !readOnly && !isLastStep ? (
            <button
              className="question-btn question-btn--next"
              onClick={goNext}
              disabled={submitting}
              title={formatShortcut('Tab for next')}
            >
              Next
              <ArrowRight size={16} />
            </button>
          ) : !readOnly ? (
            <button
              className="question-btn question-btn--submit"
              onClick={handleSubmit}
              disabled={!allAnswered || submitting}
              title={
                !allAnswered
                  ? 'Answer all questions before submitting'
                  : formatShortcut('Ctrl+Enter to submit')
              }
            >
              <Check size={16} />
              {submitting ? 'Sending...' : 'Submit'}
            </button>
          ) : null}
        </div>
      </div>
    </div>
  );
}

// --- Individual Question ---

interface QuestionItemProps {
  question: UserQuestion;
  answer: string | undefined;
  otherText: string;
  multiSelected: Set<string>;
  focusedPreview: string | undefined;
  notesExpanded: boolean;
  notesText: string;
  focusedIndex: number;
  otherInputRef: React.RefObject<HTMLTextAreaElement | null>;
  readOnly: boolean;
  onSelect: (questionText: string, value: string) => void;
  onOtherText: (questionText: string, value: string) => void;
  onMultiToggle: (questionText: string, label: string) => void;
  onFocusPreview: (questionText: string, preview: string) => void;
  onToggleNotes: (questionText: string) => void;
  onSetNotes: (questionText: string, notes: string) => void;
  onFocusIndex: (index: number) => void;
}

function QuestionItem({
  question: q,
  answer,
  otherText,
  multiSelected,
  focusedPreview,
  notesExpanded,
  notesText,
  focusedIndex,
  otherInputRef,
  readOnly,
  onSelect,
  onOtherText,
  onMultiToggle,
  onFocusPreview,
  onToggleNotes,
  onSetNotes,
  onFocusIndex,
}: QuestionItemProps) {
  const isPreviewMode = hasPreviewOptions(q);
  const isMulti = q.multiSelect;
  const scopedFootnotes = useScopedFootnoteProps();

  // Determine which preview to show: focused option's preview takes priority
  const activePreview = (() => {
    if (!isPreviewMode) return undefined;
    // Show preview for the focused option (keyboard navigation)
    if (focusedIndex < q.options.length) {
      const focusedOpt = q.options[focusedIndex];
      if (focusedOpt?.preview) return focusedOpt.preview;
    }
    // Fall back to hover-focused preview
    if (focusedPreview) return focusedPreview;
    // Fall back to selected option's preview
    if (answer && answer !== OTHER_SENTINEL) {
      const opt = q.options.find((o) => o.label === answer);
      return opt?.preview;
    }
    // Default: first option with a preview
    return q.options.find((o) => o.preview)?.preview;
  })();

  /** Render the "Other" element. In preview mode, it's a plain radio (no inline input). */
  const renderOtherOption = () => {
    const otherIndex = q.options.length;
    const isOtherFocused = focusedIndex === otherIndex;
    const otherSelected = isMulti
      ? multiSelected.has(OTHER_SENTINEL)
      : answer === OTHER_SENTINEL;

    // In preview mode: "Other" is a plain radio option (text input lives in the preview pane)
    if (isPreviewMode) {
      return (
        <div
          key="__other__"
          className={`question-option${otherSelected ? ' selected' : ''}${isOtherFocused ? ' focused' : ''}`}
          onClick={() => onSelect(q.question, OTHER_SENTINEL)}
          onMouseEnter={() => onFocusIndex(otherIndex)}
          title="Select Other"
        >
          <input
            type="radio"
            name={q.question}
            checked={otherSelected}
            onChange={() => onSelect(q.question, OTHER_SENTINEL)}
            tabIndex={-1}
          />
          <span className="question-option-label">Other</span>
        </div>
      );
    }

    // Non-preview mode: "Other" with inline text input
    return (
      <div
        key="__other__"
        className={`question-other${otherSelected ? ' selected' : ''}${isOtherFocused ? ' focused' : ''}`}
        onClick={() => {
          if (isMulti) {
            onMultiToggle(q.question, OTHER_SENTINEL);
          } else {
            onSelect(q.question, OTHER_SENTINEL);
          }
          setTimeout(() => otherInputRef.current?.focus(), 0);
        }}
        onMouseEnter={() => onFocusIndex(otherIndex)}
        title={isMulti ? 'Toggle Other answer' : 'Select Other and write an answer'}
      >
        <input
          type={isMulti ? 'checkbox' : 'radio'}
          name={q.question}
          checked={otherSelected}
          onChange={() => {
            if (isMulti) {
              onMultiToggle(q.question, OTHER_SENTINEL);
            } else {
              onSelect(q.question, OTHER_SENTINEL);
            }
          }}
          onClick={(e) => {
            e.stopPropagation();
            setTimeout(() => otherInputRef.current?.focus(), 0);
          }}
          tabIndex={-1}
          title={isMulti ? 'Toggle Other answer' : 'Select Other answer'}
          aria-label={isMulti ? 'Toggle Other answer' : 'Select Other answer'}
        />
        <textarea
          ref={otherInputRef as React.RefObject<HTMLTextAreaElement>}
          className="question-other-input"
          placeholder="Other..."
          value={otherText}
          onChange={(e) => onOtherText(q.question, e.target.value)}
          onFocus={() => {
            onFocusIndex(otherIndex);
            if (isMulti) {
              if (!multiSelected.has(OTHER_SENTINEL)) {
                onMultiToggle(q.question, OTHER_SENTINEL);
              }
            } else {
              onSelect(q.question, OTHER_SENTINEL);
            }
          }}
          rows={1}
          tabIndex={-1}
          title="Write a custom answer"
          aria-label="Write a custom answer"
        />
      </div>
    );
  };

  const renderOptions = () => {
    const optionElements = q.options.map((opt, index) => {
      const isFocused = focusedIndex === index;

      if (isMulti) {
        const checked = multiSelected.has(opt.label);
        return (
          <div
            key={opt.label}
            className={`question-option${checked ? ' selected' : ''}${isFocused ? ' focused' : ''}`}
            onClick={() => onMultiToggle(q.question, opt.label)}
            onMouseEnter={() => onFocusIndex(index)}
            title={`${checked ? 'Remove' : 'Select'} ${opt.label}`}
          >
            <input
              type="checkbox"
              checked={checked}
              onChange={() => onMultiToggle(q.question, opt.label)}
              onClick={(e) => e.stopPropagation()}
              tabIndex={-1}
            />
            <div className="question-option-content">
              <span className="question-option-label">{opt.label}</span>
              {opt.description && (
                <span className="question-option-description">
                  {opt.description}
                </span>
              )}
            </div>
          </div>
        );
      }

      const selected = answer === opt.label;
      return (
        <div
          key={opt.label}
          className={`question-option${selected ? ' selected' : ''}${isFocused ? ' focused' : ''}`}
          onClick={() => onSelect(q.question, opt.label)}
          onMouseEnter={() => {
            onFocusIndex(index);
            if (isPreviewMode && opt.preview) {
              onFocusPreview(q.question, opt.preview);
            }
          }}
          title={`Select ${opt.label}`}
        >
          <input
            type="radio"
            name={q.question}
            checked={selected}
            onChange={() => onSelect(q.question, opt.label)}
            tabIndex={-1}
          />
          <div className="question-option-content">
            <span className="question-option-label">{opt.label}</span>
            {opt.description && (
              <span className="question-option-description">
                {opt.description}
              </span>
            )}
          </div>
        </div>
      );
    });

    return [...optionElements, renderOtherOption()];
  };

  return (
    <div className="question-item" aria-readonly={readOnly}>
      <span className="question-header">{q.header}</span>
      <div className="question-text">
        <ReactMarkdown
          remarkPlugins={QUESTION_REMARK_PLUGINS}
          remarkRehypeOptions={scopedFootnotes.remarkRehypeOptions}
          rehypePlugins={scopedFootnotes.rehypePlugins}
          components={CONVERSATION_MARKDOWN_COMPONENTS}
          urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
        >
          {q.question}
        </ReactMarkdown>
      </div>

      {isPreviewMode ? (
        <div className="question-preview-layout">
          <div className="question-options">
            {renderOptions()}
            {answer !== OTHER_SENTINEL && (
              <span className="question-notes-hint">Press n to add notes</span>
            )}
          </div>
          <div
            className={`question-preview-pane${answer !== OTHER_SENTINEL && !activePreview ? ' question-preview-pane--empty' : ''}`}
          >
            {answer === OTHER_SENTINEL ? (
              <textarea
                className="question-preview-other-input"
                placeholder="Describe your preferred approach..."
                value={otherText}
                onChange={(e) => onOtherText(q.question, e.target.value)}
                autoFocus
                title="Describe your preferred approach"
                aria-label="Describe your preferred approach"
              />
            ) : (
              activePreview || 'Select an option to preview'
            )}
          </div>
        </div>
      ) : (
        <div className="question-options">{renderOptions()}</div>
      )}

      {/* Notes only for single-select with previews, not when Other is selected */}
      {isPreviewMode && answer !== OTHER_SENTINEL && (
        <div className="question-notes">
          <button
            className="question-notes-toggle"
            onClick={() => onToggleNotes(q.question)}
            tabIndex={-1}
            title={notesExpanded ? 'Hide optional notes' : 'Add optional notes for the agent'}
          >
            {notesExpanded ? (
              <ChevronDown size={14} />
            ) : (
              <ChevronRight size={14} />
            )}
            Add notes
          </button>
          {notesExpanded && (
            <textarea
              placeholder="Optional notes for the agent..."
              value={notesText}
              onChange={(e) => onSetNotes(q.question, e.target.value)}
              rows={2}
              title="Optional notes for the agent"
              aria-label="Optional notes for the agent"
            />
          )}
        </div>
      )}
    </div>
  );
}