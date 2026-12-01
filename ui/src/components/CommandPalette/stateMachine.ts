import type { PaletteState, PaletteEvent, PaletteItem, PaletteAction } from './types';
import { fuzzyMatch } from './fuzzyMatch';

export const initialState: PaletteState = { status: 'closed' };

/**
 * Pure state transition function for the command palette.
 * All state changes go through here — no side effects.
 *
 * Sources are async and handled outside the state machine (in the component
 * via useEffect). The state machine only needs actions for the synchronous
 * action-mode fuzzy match.
 */
export function transition(
  state: PaletteState,
  event: PaletteEvent,
  actions?: PaletteAction[],
): PaletteState {
  switch (event.type) {
    case 'OPEN': {
      if (state.status === 'open') return state;
      return {
        status: 'open',
        mode: 'search',
        scope: 'global',
        query: '',
        rawInput: '',
        selectedIndex: 0,
        results: [],
        searchStatus: { kind: 'idle' },
      };
    }

    case 'CLOSE':
      return { status: 'closed' };

    case 'SET_QUERY': {
      if (state.status !== 'open') return state;
      const rawInput = event.rawInput;
      const isAction = rawInput.startsWith('>');
      const conversationSlugScopeMatch = isAction ? null : rawInput.match(/^cs\s(.*)$/s);
      const conversationContentScopeMatch = isAction ? null : rawInput.match(/^c\s(.*)$/s);
      const scopedQuery = conversationSlugScopeMatch?.[1] ?? conversationContentScopeMatch?.[1];
      const query = isAction
        ? rawInput.slice(1).trimStart()
        : scopedQuery?.trim() ?? rawInput;
      const mode = isAction ? 'action' : 'search';
      const scope = conversationSlugScopeMatch
        ? 'conversation-slugs'
        : conversationContentScopeMatch
          ? 'conversation-content'
          : 'global';

      // Action mode computes from its in-memory list. Search mode clears prior
      // results synchronously so rows from a previous query or scope cannot be
      // selected while the debounced async search is pending.
      const results = isAction
        ? getActionResults(query, actions ?? [])
        : [];

      return {
        ...state,
        mode,
        scope,
        query,
        rawInput,
        selectedIndex: 0,
        results,
        searchStatus: isAction
          ? { kind: 'ready' }
          : scope === 'conversation-content' && query.trim().length === 0
            ? { kind: 'awaiting-query' }
            : { kind: 'idle' },
      };
    }

    case 'SEARCH_AWAITING_QUERY': {
      if (state.status !== 'open' || state.mode !== 'search') return state;
      return { ...state, searchStatus: { kind: 'awaiting-query' } };
    }

    case 'SEARCH_DEBOUNCING': {
      if (state.status !== 'open' || state.mode !== 'search') return state;
      return { ...state, searchStatus: { kind: 'debouncing' } };
    }

    case 'SEARCH_LOADING': {
      if (state.status !== 'open' || state.mode !== 'search') return state;
      return { ...state, searchStatus: { kind: 'loading' } };
    }

    case 'SEARCH_WARMING': {
      if (state.status !== 'open' || state.mode !== 'search') return state;
      return { ...state, searchStatus: { kind: 'warming', message: event.message } };
    }

    case 'SEARCH_ERROR': {
      if (state.status !== 'open' || state.mode !== 'search') return state;
      return { ...state, searchStatus: { kind: 'error', message: event.message } };
    }

    case 'SET_RESULTS': {
      if (state.status !== 'open') return state;
      return { ...state, results: event.results, selectedIndex: 0, searchStatus: { kind: 'ready' } };
    }

    case 'REPLACE_SOURCE_RESULTS': {
      if (state.status !== 'open' || state.mode !== 'search' || state.searchStatus.kind !== 'ready') return state;
      const highlighted = state.results[event.hoverIndex ?? state.selectedIndex];
      const results = [...state.results.filter((item) => item.sourceId !== event.sourceId), ...event.results];
      const kept = results.findIndex((item) => (
        item.sourceId === highlighted?.sourceId && item.id === highlighted.id
      ));
      return { ...state, results, selectedIndex: kept >= 0 ? kept : Math.max(0, Math.min(event.hoverIndex ?? state.selectedIndex, results.length - 1)) };
    }

    case 'SELECT_NEXT': {
      if (state.status !== 'open' || state.results.length === 0) return state;
      const next = state.selectedIndex + 1;
      return {
        ...state,
        selectedIndex: next >= state.results.length ? state.results.length - 1 : next,
      };
    }

    case 'SELECT_PREV': {
      if (state.status !== 'open' || state.results.length === 0) return state;
      const prev = state.selectedIndex - 1;
      return {
        ...state,
        selectedIndex: prev < 0 ? 0 : prev,
      };
    }

    case 'CONFIRM': {
      if (state.status !== 'open') return state;
      return { status: 'closed' };
    }
  }
}

function getActionResults(query: string, actions: PaletteAction[]): PaletteItem[] {
  const items: PaletteItem[] = actions.map(a => {
    const item: PaletteItem = {
      id: a.id,
      title: a.title,
      category: a.category || 'Actions',
      sourceId: 'actions',
      metadata: { actionId: a.id },
    };
    if (a.shortcut) item.subtitle = a.shortcut;
    if (a.icon) item.icon = a.icon;
    return item;
  });

  if (!query) return items;
  return fuzzyMatch(items, query, item => item.title);
}
