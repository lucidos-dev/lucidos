import libraryUrl from 'mermaid/dist/mermaid.min.js?url';
import { pageState } from '../store/workspaceState';
import { pageFetch, pageWait } from '../store/workspaceRun';
const pending = pageState<Promise<string> | undefined>(undefined);
export function loadMermaidLibrary(): Promise<string> {
  return pending.current ??= pageFetch(libraryUrl).then((response) => {
    if (!response.ok) throw new Error('Could not load the diagram renderer');
    return pageWait(response.text());
  }).catch((error: unknown) => {
    pending.current = undefined;
    throw error;
  });
}
