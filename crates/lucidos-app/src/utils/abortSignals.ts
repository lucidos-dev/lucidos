export function combineAbortSignals(first: AbortSignal, second: AbortSignal): AbortSignal {
  if (typeof AbortSignal.any === 'function') return AbortSignal.any([first, second]);
  const controller = new AbortController();
  const abortFrom = (source: AbortSignal) => {
    first.removeEventListener('abort', onFirst);
    second.removeEventListener('abort', onSecond);
    if (!controller.signal.aborted) controller.abort(source.reason);
  };
  const onFirst = () => abortFrom(first);
  const onSecond = () => abortFrom(second);
  if (first.aborted) abortFrom(first);
  else if (second.aborted) abortFrom(second);
  else {
    first.addEventListener('abort', onFirst, { once: true });
    second.addEventListener('abort', onSecond, { once: true });
  }
  return controller.signal;
}
