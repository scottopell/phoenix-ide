type EscapeOwner = () => void;

let owner: EscapeOwner | null = null;

/** Gives a transient surface the next Escape ahead of every other handler. */
export function claimTopmostEscape(next: EscapeOwner): () => void {
  owner = next;
  return () => { if (owner === next) owner = null; };
}

// Window capture listeners run in registration order and cannot stop earlier
// ones, so this one is registered at module evaluation, before any component
// effect. `useFocusScope` imports it so that a lazily loaded owner cannot make
// it late.
if (typeof window !== 'undefined') {
  window.addEventListener('keydown', (event) => {
    if (owner === null || event.key !== 'Escape' || event.isComposing) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    owner();
  }, true);
}
