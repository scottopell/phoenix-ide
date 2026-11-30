/** Resize the happy-dom window; `matchMedia` evaluates against the new size. */
export function setTestViewportWidth(width: number) {
  (window as unknown as {
    happyDOM: { setViewport: (viewport: { width: number }) => void }
  }).happyDOM.setViewport({ width });
}
