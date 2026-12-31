/* eslint-disable react-refresh/only-export-components */
import { useEffect, useRef } from 'react';

export type AutocompleteMode = 'path' | 'skill' | 'conversation';

interface AutocompleteItemLabel {
  id: string;
  label: string;
  subtitle?: string | undefined;
}

export type AutocompleteItem = AutocompleteItemLabel & (
  | { mode: 'path' }
  | { mode: 'skill'; argumentHint: string | null }
  | { mode: 'conversation' }
);

interface InlineAutocompleteProps {
  mode: AutocompleteMode;
  items: AutocompleteItem[];
  selectedIndex: number;
  onSelect: (item: AutocompleteItem) => void;
}

const TRIGGER_PREFIX: Record<AutocompleteMode, string> = {
  path: './',
  skill: '/',
  conversation: '@',
};

const MODE_HINT: Record<AutocompleteMode, string> = {
  path: 'path reference',
  skill: 'skill invocation',
  conversation: 'recent open conversations · title or UUID',
};

export function InlineAutocomplete({ mode, items, selectedIndex, onSelect }: InlineAutocompleteProps) {
  const listRef = useRef<HTMLDivElement>(null);
  const selectedId = items[selectedIndex]?.id;

  useEffect(() => {
    const selected = listRef.current?.querySelector<HTMLElement>('.iac-item.selected');
    selected?.scrollIntoView({ block: 'nearest' });
  }, [selectedIndex, selectedId]);

  const prefix = TRIGGER_PREFIX[mode];

  return (
    <div className="iac-dropdown" role="listbox" aria-label={`${prefix} autocomplete`}>
      <div className="iac-header">
        <span className="iac-trigger-prefix">{prefix}</span>
        <span className="iac-hint">{MODE_HINT[mode]}</span>
      </div>
      <div className="iac-list" ref={listRef}>
        {items.map((item, idx) => (
          <button
            key={item.id}
            className={`iac-item ${idx === selectedIndex ? 'selected' : ''}`}
            role="option"
            aria-selected={idx === selectedIndex}
            onClick={() => onSelect(item)}
            type="button"
          >
            <span className="iac-item-label">{item.label}</span>
            {item.subtitle !== undefined && (
              <span className="iac-item-subtitle" title={mode === 'conversation' ? item.subtitle : undefined}>{item.subtitle}</span>
            )}
          </button>
        ))}
      </div>
    </div>
  );
}

export interface TriggerState {
  mode: AutocompleteMode;
  query: string;
  triggerStart: number;
  triggerEnd: number;
}

/** Inspect the token before the caret; a new path or skill token ends an @ title query. */
export function detectTrigger(value: string, cursorPos: number): TriggerState | null {
  const beforeCursor = value.slice(0, cursorPos);
  const token = /(?:^|\s)(\/|\.\/)([^\s]*)$/u.exec(beforeCursor);
  if (token?.[1]) {
    return {
      mode: token[1] === '/' ? 'skill' : 'path',
      query: token[2] ?? '',
      triggerStart: cursorPos - token[1].length - (token[2]?.length ?? 0),
      triggerEnd: cursorPos,
    };
  }

  // A mention starts at a word boundary, not in an email, escaped text, or a Markdown destination.
  const mention = /(?:^|\s)@([^@\r\n]*)$/u.exec(beforeCursor);
  if (!mention) return null;
  const typed = mention[1] ?? '';
  if (/^\s/u.test(typed)) return null;
  return {
    mode: 'conversation',
    query: typed.replace(/^conv:/i, '').trim(),
    triggerStart: cursorPos - typed.length - 1,
    triggerEnd: cursorPos,
  };
}

export function formatConversationCompletion(title: string, id: string): string {
  const label = title.replace(/\s+/gu, ' ').trim().replace(/[\\[\]`*_~<>&]/gu, '\\$&');
  return `[${label || 'Untitled conversation'}](@conv:${id}) `;
}

export function applyCompletion(
  value: string,
  trigger: TriggerState,
  replacement: string,
): { newValue: string; newCursorPos: number } {
  const newValue =
    value.slice(0, trigger.triggerStart) + replacement + value.slice(trigger.triggerEnd);
  const newCursorPos = trigger.triggerStart + replacement.length;
  return { newValue, newCursorPos };
}
