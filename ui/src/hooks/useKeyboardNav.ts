import { useEffect, useCallback, useState } from 'react';
import { useNavigate, useLocation } from 'react-router-dom';
import { useFocusScope } from './useFocusScope';

/**
 * Global keyboard shortcuts that work on all pages.
 * Call this once in App or a layout component.
 */
export function useGlobalKeyboardShortcuts() {
  const navigate = useNavigate();
  const location = useLocation();
  const { hasActiveScope } = useFocusScope();

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (document.querySelector('dialog:modal')) return;
      // Don't handle if user is typing in an input/textarea (except Escape)
      const target = e.target as HTMLElement;
      const isInput = target.tagName === 'INPUT' ||
                      target.tagName === 'TEXTAREA' ||
                      target.isContentEditable;

      if (e.key === 'Escape') {
        // Blur any focused input first
        if (isInput) {
          target.blur();
          e.preventDefault();
          return;
        }
        // If a context menu, modal, or popover is open, let its own handler deal with it
        if (document.querySelector('.conv-item-actions, [role="menu"], [role="dialog"], [role="popover"]')) {
          return;
        }
        // Don't navigate away if an interactive panel is active
        if (hasActiveScope) return;
        // If on conversation page, go back to list
        if (location.pathname.startsWith('/c/') || location.pathname.startsWith('/conversation/') || location.pathname.startsWith('/product-conversations/') || location.pathname === '/new') {
          e.preventDefault();
          navigate('/');
        }
      }

      // Don't handle other keys in inputs
      if (isInput) return;

      if (e.key === '?') {
        e.preventDefault();
        window.dispatchEvent(new CustomEvent('toggle-shortcut-help'));
        return;
      }

      if (e.key === '/') {
        // Focus the message input if on conversation page
        if (location.pathname.startsWith('/c/') || location.pathname.startsWith('/conversation/') || location.pathname.startsWith('/product-conversations/')) {
          const input = document.querySelector('#message-input') as HTMLTextAreaElement;
          if (input) {
            e.preventDefault();
            input.focus();
          }
        }
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [navigate, location.pathname, hasActiveScope]);
}

interface KeyboardNavOptions {
  /** Items to navigate through */
  items?: { id: string; slug?: string }[];
  /** Callback when item is selected (Enter pressed) */
  onSelect?: (item: { id: string; slug?: string }) => void;
  /** Callback for new item (n key) */
  onNew?: () => void;
  /** Whether navigation is enabled (disable when input focused) */
  enabled?: boolean;
}

export function useKeyboardNav(options: KeyboardNavOptions = {}) {
  const { items = [], onSelect, onNew, enabled = true } = options;
  const navigate = useNavigate();
  const { hasActiveScope } = useFocusScope();
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selectedIndex = items.findIndex((item) => item.id === selectedId);

  useEffect(() => {
    setSelectedId(null);
  }, [items.length]);
  useEffect(() => {
    if (selectedIndex < 0) setSelectedId(null);
  }, [selectedIndex]);

  const handleKeyDown = useCallback(
    (e: KeyboardEvent) => {
      if (!enabled || hasActiveScope) return;

      const target = e.target;
      const isInteractive = target instanceof HTMLElement && (
        target.matches(
          'input, textarea, button, select, a[href], [contenteditable="true"], [role="button"]',
        ) || target.isContentEditable
      );

      if (isInteractive) return;

      switch (e.key) {
        case 'j':
        case 'ArrowDown':
          e.preventDefault();
          if (items.length > 0) {
            setSelectedId(items[Math.min(selectedIndex + 1, items.length - 1)]?.id ?? null);
          }
          break;

        case 'k':
        case 'ArrowUp':
          e.preventDefault();
          if (items.length > 0) {
            setSelectedId(items[Math.max(selectedIndex - 1, 0)]?.id ?? null);
          }
          break;

        case 'Enter':
          if (selectedIndex >= 0 && selectedIndex < items.length) {
            e.preventDefault();
            const item = items[selectedIndex];
            if (item) {
              if (onSelect) {
                onSelect(item);
              } else if (item.slug) {
                navigate(`/c/${item.slug}`);
              }
            }
          }
          break;

        case 'n':
          if (onNew) {
            e.preventDefault();
            onNew();
          }
          break;

        case 'Escape':
          // Clear selection (global handler does navigation)
          setSelectedId(null);
          break;

        case 'g':
          // gg = go to top
          if (selectedIndex !== -1) {
            setSelectedId(items[0]?.id ?? null);
          }
          break;
      }
    },
    [enabled, hasActiveScope, items, selectedIndex, onSelect, onNew, navigate]
  );

  useEffect(() => {
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [handleKeyDown]);

  // Scroll selected item into view
  useEffect(() => {
    const selectedItem = selectedIndex >= 0 ? items[selectedIndex] : undefined;
    if (selectedItem) {
      const el = document.querySelector(`[data-id="${selectedItem.id}"]`);
      el?.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    }
  }, [selectedIndex, items]);

  return { selectedId: selectedIndex >= 0 ? selectedId : null };
}
