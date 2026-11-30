type EscapeOwner = () => void;

const owners: EscapeOwner[] = [];

/** Gives a transient surface the next Escape ahead of every other handler. The
 *  latest claim wins; releasing it restores the one before. */
export function claimTopmostEscape(next: EscapeOwner): () => void {
  // A fresh function, so claims made with one handler release independently.
  const claim = () => next();
  owners.push(claim);
  return () => {
    const index = owners.indexOf(claim);
    if (index >= 0) owners.splice(index, 1);
  };
}

// Window capture listeners run in registration order and cannot stop earlier
// ones, so this one is registered at module evaluation, before any component
// effect. `useFocusScope` imports it so that a lazily loaded owner cannot make
// it late.
if (typeof window !== 'undefined') {
  window.addEventListener('keydown', (event) => {
    const owner = owners.at(-1);
    if (owner === undefined || event.key !== 'Escape' || event.isComposing) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    owner();
  }, true);
}
