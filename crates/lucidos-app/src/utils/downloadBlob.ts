import { pageTimeout } from '../store/workspaceRun';
export function downloadBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  pageTimeout(() => URL.revokeObjectURL(url), 0);
}
