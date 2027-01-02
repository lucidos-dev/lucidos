import { computed } from '@preact/signals';

import { blobPreviewUrl } from '../../api/client';
import { focusedThreadId } from '../../store/store';
import { composeDrafts, getDraft } from '../../store/composeDrafts';
import { updateCompose } from '../../store/actions/compose';
import { safeRevokeObjectUrl } from '../../utils/objectUrl';
import { pageOwned, workspaceEffect, workspaceMap, workspaceSet, workspaceState } from '../../store/workspaceState';
import { onRunEnd } from '../../store/workspaceRun';

export interface AttachedImage {
  hash: string;
  previewUrl: string;
}

const EMPTY: AttachedImage[] = pageOwned([]);

const sessionBlobUrls = workspaceMap<string, string>();

const sentSessionHashes = workspaceSet<string>();

export function rememberSessionBlobUrl(hash: string, blobUrlValue: string): void {
  if (sessionBlobUrls.has(hash)) {
    safeRevokeObjectUrl(blobUrlValue);
    return;
  }
  sessionBlobUrls.set(hash, blobUrlValue);
  onRunEnd(releaseSessionBlobUrls);
}

function dropSessionBlobUrl(hash: string): void {
  const url = sessionBlobUrls.get(hash);
  if (!url) return;
  safeRevokeObjectUrl(url);
  sessionBlobUrls.delete(hash);
}

workspaceEffect(() => {
  const drafts = composeDrafts.value;
  if (sessionBlobUrls.size === 0) return;
  const referenced = new Set<string>();
  for (const draft of drafts.values()) {
    for (const h of draft.image_hashes) referenced.add(h);
  }
  for (const hash of [...sessionBlobUrls.keys()]) {
    if (!referenced.has(hash) && !sentSessionHashes.has(hash)) dropSessionBlobUrl(hash);
  }
});

export function markHashesAsSent(hashes: readonly string[]): void {
  for (const h of hashes) sentSessionHashes.add(h);
}

export function getSessionBlobUrlForHash(hash: string): string | null {
  return sessionBlobUrls.get(hash) ?? null;
}

export function getAttachedImages(threadId: string | null): AttachedImage[] {
  const wire = getDraft(threadId).image_hashes;
  if (wire.length === 0) return EMPTY;
  return wire.map((hash) => ({
    hash,
    previewUrl: getSessionBlobUrlForHash(hash) ?? blobPreviewUrl(hash),
  }));
}

const lastAttachedImages = workspaceState<AttachedImage[]>(() => EMPTY);

export const attachedImagesForCurrentThread = computed<AttachedImage[]>(() => {
  const next = getAttachedImages(focusedThreadId.value);
  if (
    next.length === lastAttachedImages.current.length
    && next.every((img, i) =>
      img.hash === lastAttachedImages.current[i].hash && img.previewUrl === lastAttachedImages.current[i].previewUrl,
    )
  ) {
    return lastAttachedImages.current;
  }
  lastAttachedImages.current = next;
  return next;
});

export function addAttachedImageHash(threadId: string, hash: string): boolean {
  const current = getDraft(threadId).image_hashes;
  if (current.includes(hash)) return false;
  updateCompose(threadId, { image_hashes: [...current, hash] });
  return true;
}

export function removeAttachedImage(threadId: string, index: number): void {
  const next = getDraft(threadId).image_hashes.filter((_, i) => i !== index);
  updateCompose(threadId, { image_hashes: next });
}

function releaseSessionBlobUrls(): void {
  for (const url of sessionBlobUrls.values()) safeRevokeObjectUrl(url);
  sessionBlobUrls.clear();
}

export function _resetSessionBlobUrlsForTesting(): void {
  releaseSessionBlobUrls();
  sentSessionHashes.clear();
  lastAttachedImages.current = EMPTY;
}
