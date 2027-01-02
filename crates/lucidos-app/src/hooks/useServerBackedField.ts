import { useEffect, useState } from 'preact/hooks';
import { useUnsavedEdit } from './useUnsavedEdit';

export function useServerBackedField<T>(
  serverValue: T,
  isEqual: (a: T, b: T) => boolean = Object.is,
): [T, (next: T) => void] {
  const [draft, setDraft] = useState<{ touched: false } | { touched: true; value: T }>({
    touched: false,
  });
  useUnsavedEdit(draft.touched);
  useEffect(() => {
    if (draft.touched && isEqual(draft.value, serverValue)) setDraft({ touched: false });
  }, [serverValue]);
  const set = (next: T): void => {
    setDraft(isEqual(next, serverValue) ? { touched: false } : { touched: true, value: next });
  };
  return [draft.touched ? draft.value : serverValue, set];
}

export function sameJson<T>(a: T, b: T): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

export function sameSet<T extends string>(a: readonly T[], b: readonly T[]): boolean {
  if (a.length !== b.length) return false;
  const inB = new Set(b);
  return a.every((item) => inB.has(item));
}
