import { useLayoutEffect } from 'preact/hooks';
import { holdUnsavedEdit } from '../store/unsavedEdits';

export function useUnsavedEdit(unsaved: boolean): void {
  useLayoutEffect(() => {
    if (unsaved) return holdUnsavedEdit();
  }, [unsaved]);
}
