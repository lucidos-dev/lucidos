import { createLeadingEdgeGate } from '../utils/leadingEdgeGate';

const RESUME_COALESCE_MS = 1000;

export function watchResume(onResume: () => void): () => void {
  const resumeGate = createLeadingEdgeGate(RESUME_COALESCE_MS);
  function onResumeCoalesced() {
    if (!resumeGate.allow()) return;
    onResume();
  }
  function handleVisibilityChange() {
    if (document.visibilityState === 'visible') onResumeCoalesced();
  }
  document.addEventListener('visibilitychange', handleVisibilityChange);
  window.addEventListener('focus', onResumeCoalesced);
  window.addEventListener('pageshow', onResumeCoalesced);
  return () => {
    document.removeEventListener('visibilitychange', handleVisibilityChange);
    window.removeEventListener('focus', onResumeCoalesced);
    window.removeEventListener('pageshow', onResumeCoalesced);
  };
}
