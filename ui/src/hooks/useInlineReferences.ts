import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useSyncExternalStore,
  type KeyboardEvent,
  type RefObject,
} from 'react';
import { createElement, type ReactNode } from 'react';
import { api } from '../api';
import type { ProductConversationListRow, ProductCreationResolution, SkillEntry } from '../api';
import {
  getProductConversationListSnapshot,
  subscribeProductConversationList,
} from '../conversation/productConversationList';
import { useScopedState } from './useScopedState';
import {
  InlineAutocomplete,
  detectTrigger,
  applyCompletion,
  formatConversationCompletion,
} from '../components/InlineAutocomplete';
import type { AutocompleteItem, TriggerState } from '../components/InlineAutocomplete';
import { fuzzyMatch } from '../components/CommandPalette/fuzzyMatch';

const RECENT_CONVERSATION_LIMIT = 100;
const CONVERSATION_RESULT_LIMIT = 20;
const PRODUCT_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

const noConversationList = () => null;
const skipConversationSubscription = () => () => {};

function recentConversationItems(rows: readonly ProductConversationListRow[]): AutocompleteItem[] {
  const items: AutocompleteItem[] = [];
  // The authorized list is newest first. Ignore cached History rows.
  for (const row of rows) {
    const id = row.product_conversation_id;
    if (row.lifecycle.state !== 'open' || !PRODUCT_UUID.test(id)) continue;
    const label = row.presentation.display_name;
    items.push({ mode: 'conversation', id, label, subtitle: id });
    if (items.length === RECENT_CONVERSATION_LIMIT) break;
  }
  return items;
}

function filterConversationItems(items: AutocompleteItem[], query: string): AutocompleteItem[] {
  if (!query) return items.slice(0, CONVERSATION_RESULT_LIMIT);
  const key = query.toLowerCase();
  const uuidMatches = items.filter((item) => item.id.toLowerCase().startsWith(key));
  const titleMatches = fuzzyMatch(items, query, (item) => item.label);
  const matches = /^[0-9a-f]{8}(?:-[0-9a-f-]*)?$/i.test(key)
    ? [...uuidMatches, ...titleMatches]
    : [...titleMatches, ...uuidMatches];
  return [...new Set(matches)].slice(0, CONVERSATION_RESULT_LIMIT);
}

/** Shared composer autocomplete; only file and skill discovery need a working directory. */
export interface UseInlineReferencesParams {
  /**
   * Directory to resolve `./path` / `/skill` candidates against.
   * `undefined`/empty disables file and skill fetching, not conversation discovery.
   * The skill/file candidate caches are keyed on this.
   */
  cwd: string | undefined;
  /**
   * Whether the caller has finished resolving the root represented by `cwd`.
   */
  discoveryReady?: boolean;
  /** Whether this composer supports inline completions at all. */
  enabled?: boolean;
  /** Root selection for pre-creation file and skill discovery. */
  resolution?: ProductCreationResolution;
  /**
   * Identity of the composer this engine belongs to: a conversation id for an
   * in-conversation composer, a stable key for the new-conversation composer.
   * Transient UI state (active trigger, in-flight results, expansion error,
   * skill hint, selection index) resets when this changes. Without it, two
   * conversations sharing a `cwd` — rendered by the same component tree across
   * a route-param change — would leak one's stale expansion error (and dropdown)
   * into the other, wrongly disabling Send.
   */
  scopeKey: string | undefined;
  /** The composer textarea — used to read caret position for trigger detection. */
  textareaRef: RefObject<HTMLTextAreaElement>;
  /** Current composer text (already merged with any in-progress voice input). */
  value: string;
  /** Apply a completion's replacement text back into the composer. */
  setValue: (next: string) => void;
}

export interface InlineReferences {
  /** True while a trigger is active (an autocomplete dropdown may be shown). */
  active: boolean;
  /** Argument-hint ghost text shown after a skill is chosen (REQ-IR-005). */
  skillArgumentHint: string | null;
  /** Inline expansion error (REQ-IR-007); set by the send path, cleared on edit. */
  expansionError: string | null;
  setExpansionError: (e: string | null) => void;
  /** Notify the engine the composer text changed (keystroke, voice, paste). */
  onValueChange: (next: string) => void;
  /** Notify the engine the caret moved (arrow keys, click). */
  onSelectionChange: () => void;
  /**
   * Intercept autocomplete navigation/confirmation keys. Returns `true` when
   * the key was consumed (the caller should not run its own handling).
   */
  onKeyDown: (e: KeyboardEvent<HTMLTextAreaElement>) => boolean;
  /** Close the dropdown and clear ghost text (call when a message is sent). */
  reset: () => void;
  /** The autocomplete dropdown overlay, ready to render (null when hidden). */
  dropdown: ReactNode;
}

export function useInlineReferences({
  cwd,
  discoveryReady = true,
  enabled = true,
  resolution,
  scopeKey,
  textareaRef,
  value,
  setValue,
}: UseInlineReferencesParams): InlineReferences {
  const discoveryOpts = useMemo<ProductCreationResolution>(
    () => resolution ?? { kind: 'direct' },
    [resolution],
  );
  const discoveryKey = cwd ? JSON.stringify([cwd, discoveryOpts]) : undefined;
  // Transient UI state is keyed on the composer identity (`scopeKey`) so it
  // resets when the composer switches conversations, even within one `cwd`.
  const [trigger, setActiveTrigger] = useScopedState<TriggerState | null>(scopeKey, null);
  const rootReady = Boolean(cwd) && discoveryReady;
  const activeTrigger = enabled && (rootReady || trigger?.mode === 'conversation') ? trigger : null;
  const conversationActive = activeTrigger?.mode === 'conversation';
  const conversationList = useSyncExternalStore(
    conversationActive ? subscribeProductConversationList : skipConversationSubscription,
    conversationActive ? getProductConversationListSnapshot : noConversationList,
  );
  const conversationRows = conversationList?.rows;
  const conversationItems = useMemo(
    () => conversationRows ? recentConversationItems(conversationRows) : [],
    [conversationRows],
  );
  /**
   * File search results fetched from the server.
   */
  const [fileAcItems, setFileAcItems] = useScopedState<AutocompleteItem[]>(scopeKey, []);
  /** Inline error when a /skill fails to expand (REQ-IR-007). */
  const [expansionError, setExpansionError] = useScopedState<string | null>(scopeKey, null);
  /** Argument hint ghost text shown after a skill is selected (REQ-IR-005). */
  const [skillArgumentHint, setSkillArgumentHint] = useScopedState<string | null>(scopeKey, null);
  const [selectedId, setSelectedId] = useScopedState<string | null>(scopeKey, null);

  // The skill catalog is a property of the resolution root (directory + ref),
  // so it is keyed on `discoveryKey` and shared across composers on the same root.
  /** Cached skill list for the current resolution root (REQ-IR-005). */
  const [skillItems, setSkillItems] = useScopedState<SkillEntry[]>(discoveryKey, []);

  /** Aborts any in-flight file search request. */
  const searchAbortRef = useRef<AbortController | null>(null);
  /** Guards against duplicate in-flight skill fetches. Holds the `discoveryKey`
   *  of the in-flight request (undefined when idle) so a fetch for root A does
   *  not suppress the fetch for root B after a switch. */
  const fetchingSkillsKeyRef = useRef<string | undefined>(undefined);
  /**
   * Latest requested `discoveryKey`. A fetch issued for root A may resolve after
   * the composer has switched to root B; comparing against this ref lets the
   * late response be discarded instead of populating B with A's results.
   */
  const latestKeyRef = useRef(discoveryKey);
  latestKeyRef.current = discoveryKey;

  const mode = activeTrigger?.mode;
  const query = activeTrigger?.query;
  const filteredItems = useMemo<AutocompleteItem[]>(() => {
    switch (mode) {
      case 'conversation':
        return filterConversationItems(conversationItems, query ?? '');
      case 'path':
        return fuzzyMatch(fileAcItems, query ?? '', (item) => item.label);
      case 'skill':
        return fuzzyMatch(skillItems, query ?? '', (item) => item.name).map((s) => ({
          mode: 'skill',
          id: s.name,
          label: s.name,
          subtitle: s.description,
          argumentHint: s.argument_hint ?? null,
        }));
      default:
        return [];
    }
  }, [mode, query, skillItems, fileAcItems, conversationItems]);

  const fetchFileItems = useCallback(
    async (query: string) => {
      if (!cwd) return;

      searchAbortRef.current?.abort();
      const controller = new AbortController();
      searchAbortRef.current = controller;

      try {
        const result = await api.searchProjectFiles(cwd, query, 50, discoveryOpts, controller.signal);
        // Drop the response if the resolution root changed while it was in flight.
        if (controller.signal.aborted || latestKeyRef.current !== discoveryKey) return;
        const items: AutocompleteItem[] = result.items.map((entry) => ({
          mode: 'path',
          id: entry.path,
          label: entry.path,
          // Extension-based hint: anything the viewer can't show as text is
          // flagged binary.
          ...(entry.viewer.kind === 'text' ? {} : { subtitle: 'binary' }),
        }));
        setFileAcItems(items);
      } catch (err) {
        if (err instanceof Error && err.name === 'AbortError') return;
        console.warn('File search failed:', err);
        setFileAcItems([]);
      }
    },
    [cwd, discoveryKey, discoveryOpts, setFileAcItems],
  );

  /** Fetch and cache available skills for this resolution root (once per key). */
  const fetchSkillItems = useCallback(async () => {
    if (!cwd) return;
    if (fetchingSkillsKeyRef.current === discoveryKey) return;
    fetchingSkillsKeyRef.current = discoveryKey;
    try {
      const result = await api.listProjectSkills(cwd, discoveryOpts);
      // Drop the response if the resolution root changed while it was in flight.
      if (latestKeyRef.current !== discoveryKey) return;
      setSkillItems(result.skills);
    } catch (err) {
      console.warn('Skill list failed:', err);
      if (latestKeyRef.current === discoveryKey) setSkillItems([]);
    } finally {
      if (fetchingSkillsKeyRef.current === discoveryKey) fetchingSkillsKeyRef.current = undefined;
    }
  }, [cwd, discoveryKey, discoveryOpts, setSkillItems]);

  // Directory discovery doesn't run for @. Conversation candidates come from the shared list.
  useEffect(() => {
    if (mode !== 'path') setFileAcItems([]);
    if (mode === 'skill') {
      if (skillItems.length === 0) {
        void fetchSkillItems();
      }
      return;
    }

    if (mode !== 'path') return;
    const timer = setTimeout(() => {
      void fetchFileItems(query ?? '');
    }, 80);

    return () => {
      clearTimeout(timer);
      searchAbortRef.current?.abort();
    };
  }, [mode, query, fetchFileItems, fetchSkillItems, skillItems.length, setFileAcItems]);

  const onValueChange = useCallback(
    (newValue: string) => {
      // Clear expansion error on edit.
      setExpansionError(null);

      const ta = textareaRef.current;
      const cursor = ta?.selectionStart ?? newValue.length;
      setActiveTrigger(detectTrigger(newValue, cursor));
    },
    [setActiveTrigger, setExpansionError, textareaRef],
  );

  const onSelectionChange = useCallback(() => {
    // Re-detect trigger on cursor movement (arrow keys, click).
    const ta = textareaRef.current;
    if (ta) {
      setActiveTrigger(detectTrigger(value, ta.selectionStart));
    }
  }, [value, setActiveTrigger, textareaRef]);

  const pendingCaret = useRef<{ value: string; scopeKey: string | undefined; position: number } | null>(null);
  useLayoutEffect(() => {
    const pending = pendingCaret.current;
    pendingCaret.current = null;
    const ta = textareaRef.current;
    if (!ta || pending?.value !== value || pending.scopeKey !== scopeKey) return;
    ta.setSelectionRange(pending.position, pending.position);
    ta.focus();
  }, [scopeKey, textareaRef, value]);

  const handleAcSelect = useCallback(
    (item: AutocompleteItem) => {
      if (!activeTrigger || activeTrigger.mode !== item.mode) return;

      let replacement: string;
      let advanceOverExistingSpace = 0;
      switch (item.mode) {
        case 'skill':
          replacement = `/${item.label} `;
          setSkillArgumentHint(item.argumentHint);
          break;
        case 'path':
          replacement = `./${item.label} `;
          break;
        case 'conversation':
          replacement = formatConversationCompletion(item.label, item.id);
          if (value[activeTrigger.triggerEnd] === ' ') {
            replacement = replacement.trimEnd();
            advanceOverExistingSpace = 1;
          }
          break;
      }

      const { newValue, newCursorPos } = applyCompletion(value, activeTrigger, replacement);
      pendingCaret.current = { value: newValue, scopeKey, position: newCursorPos + advanceOverExistingSpace };
      setValue(newValue);
      setActiveTrigger(null);
    },
    [activeTrigger, scopeKey, value, setValue, setActiveTrigger, setSkillArgumentHint],
  );

  // Clear argument hint when the user types past the skill name or clears input.
  useEffect(() => {
    if (skillArgumentHint === null) return;
    const text = value;
    const match = /^\/\S+\s(.*)/.exec(text.trimStart());
    if (match !== null && (match[1] ?? '').length > 0) {
      setSkillArgumentHint(null);
    } else if (!text.trimStart().startsWith('/')) {
      setSkillArgumentHint(null);
    }
  }, [value, skillArgumentHint, setSkillArgumentHint]);

  const selectedIndex = Math.max(0, filteredItems.findIndex((item) => item.id === selectedId));

  useEffect(() => {
    setSelectedId(null);
  }, [mode, query, activeTrigger?.triggerStart, setSelectedId]);

  const onKeyDown = useCallback(
    (e: KeyboardEvent<HTMLTextAreaElement>): boolean => {
      if (!activeTrigger) return false;
      if (e.key === 'Escape' && (conversationActive || filteredItems.length > 0)) {
        e.preventDefault();
        setActiveTrigger(null);
        return true;
      }
      if (filteredItems.length === 0) return false;

      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        const step = e.key === 'ArrowDown' ? 1 : -1;
        const nextIndex = Math.max(0, Math.min(selectedIndex + step, filteredItems.length - 1));
        setSelectedId(filteredItems[nextIndex]?.id ?? null);
        e.preventDefault();
        return true;
      }
      if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey)) {
        const item = filteredItems[selectedIndex];
        if (item) {
          e.preventDefault();
          handleAcSelect(item);
          return true;
        }
      }
      return false;
    },
    [activeTrigger, conversationActive, filteredItems, selectedIndex, handleAcSelect, setSelectedId, setActiveTrigger],
  );

  const reset = useCallback(() => {
    setActiveTrigger(null);
    setSkillArgumentHint(null);
  }, [setActiveTrigger, setSkillArgumentHint]);

  const dropdown = mode && filteredItems.length > 0 ? createElement(InlineAutocomplete, {
    mode,
    items: filteredItems,
    selectedIndex,
    onSelect: handleAcSelect,
  }) : null;

  return {
    active: activeTrigger !== null,
    skillArgumentHint,
    expansionError,
    setExpansionError,
    onValueChange,
    onSelectionChange,
    onKeyDown,
    reset,
    dropdown,
  };
}
