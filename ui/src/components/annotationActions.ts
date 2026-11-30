import type { DraftAnnotation } from '../conversation/AnnotationDraftStore';

/** Pointer, focus and activation of an item, popover row or sheet row that stands for `ids`. */
export interface AnnotationActions {
  hover: (ids: readonly string[] | null) => void;
  focus: (event: React.FocusEvent<HTMLElement>, ids: readonly string[]) => void;
  blur: (event: React.FocusEvent<HTMLElement>) => void;
}

export function annotationHandlers(ids: readonly string[], { hover, focus, blur }: AnnotationActions) {
  return {
    onPointerEnter: (event: React.PointerEvent) => { if (event.pointerType !== 'touch') hover(ids); },
    onPointerLeave: () => hover(null),
    onFocus: (event: React.FocusEvent<HTMLElement>) => focus(event, ids),
    onBlur: blur,
  };
}

export const editLabel = (annotation: DraftAnnotation) => `${annotation.submission === null ? 'Edit' : 'Inspect'} annotation ${annotation.number}`;
