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
  conversation: 'open on this server · title or UUID · use @conv: for / in titles',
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

export function detectTrigger(value: string, cursorPos: number): TriggerState | null {
  const beforeCursor = value.slice(0, cursorPos);
  const lineStart = Math.max(beforeCursor.lastIndexOf('\n'), beforeCursor.lastIndexOf('\r')) + 1;
  const line = beforeCursor.slice(lineStart);
  // Only a boundary @ starts a query. An @ inside a title's email address is ordinary text.
  let lastAt: number | undefined;
  let lastExplicitAt: number | undefined;
  for (const match of line.matchAll(/(?<!\S)@(conv:)?/giu)) {
    lastAt = match.index;
    if (match[1]) lastExplicitAt = match.index;
  }
  const mentionStart = lastExplicitAt ?? lastAt;
  const explicit = lastExplicitAt !== undefined;
  const typed = mentionStart === undefined ? '' : line.slice(mentionStart + (explicit ? '@conv:'.length : 1));

  // Plain @ yields to file/skill completion; @conv: keeps slash-led title words.
  const token = explicit ? null : /(?:^|\s)(\/|\.\/)([^\s]*)$/u.exec(line);
  if (token?.[1]) {
    return {
      mode: token[1] === '/' ? 'skill' : 'path',
      query: token[2] ?? '',
      triggerStart: cursorPos - token[1].length - (token[2]?.length ?? 0),
      triggerEnd: cursorPos,
    };
  }

  if (mentionStart === undefined || (!explicit && /^\s/u.test(typed))) return null;
  return {
    mode: 'conversation',
    query: typed.trim(),
    triggerStart: lineStart + mentionStart,
    triggerEnd: cursorPos,
  };
}

export function formatConversationCompletion(title: string, id: string): string {
  // A title is display text, not a /skill or ./path token, even after Unicode whitespace.
  const label = title.replace(/[\s\p{White_Space}]+/gu, ' ').trim().replace(/[\\[\]`*_~<>&/]|(?<= )@/gu, '\\$&');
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
