import type { BlobUploadItem } from '@/bridge/generated';

export const CHAT_DRAFT = 'chat';
export const EMPTY_UPLOAD_IDS: readonly string[] = [];

/** Panel drafts share a staging table. The Pet selection belongs to its native overlay. */
export interface DraftUploads {
  blobUploads: Record<string, BlobUploadItem>;
  draftUploadIds: Record<string, string[]>;
}

export function newDraftPaths(
  state: DraftUploads,
  draft: string,
  paths: readonly string[],
): string[] {
  const known = new Set(
    resolveStagedUploads(state.draftUploadIds[draft] ?? [], state.blobUploads).map(
      (item) => item.localPath,
    ),
  );
  return [...new Set(paths.map((p) => p.trim()).filter((p) => p && !known.has(p)))];
}

/** A progress or failure event can arrive before the reply to a stage command. */
export function addDraftUploads(
  state: DraftUploads,
  draft: string,
  created: readonly BlobUploadItem[],
): DraftUploads {
  const blobUploads = { ...state.blobUploads };
  const ids = new Set(state.draftUploadIds[draft]);
  for (const item of created) {
    blobUploads[item.uploadId] ??= item;
    ids.add(item.uploadId);
  }
  return { blobUploads, draftUploadIds: { ...state.draftUploadIds, [draft]: [...ids] } };
}

/** Reconcile every draft with the complete native table, including inactive Bot drafts. */
export function replaceUploads(
  state: DraftUploads,
  items: readonly BlobUploadItem[],
): DraftUploads {
  const blobUploads = Object.fromEntries(items.map((item) => [item.uploadId, item]));
  const draftUploadIds = { ...state.draftUploadIds };
  for (const [draft, ids] of Object.entries(draftUploadIds)) {
    const live = ids.filter((id) => Object.hasOwn(blobUploads, id));
    if (!live.length) delete draftUploadIds[draft];
    else if (live.length !== ids.length) draftUploadIds[draft] = live;
  }
  return { blobUploads, draftUploadIds };
}

/** Sending or removing a selection must leave later additions intact. */
export function removeUploads(state: DraftUploads, ids: readonly string[]): DraftUploads {
  if (!ids.length) return state;
  const removed = new Set(ids);
  return replaceUploads(
    state,
    Object.values(state.blobUploads).filter((item) => !removed.has(item.uploadId)),
  );
}

export interface StagedAttachmentGate {
  hasAttachments: boolean;
  allReady: boolean;
  hasPending: boolean;
  hasFailed: boolean;
  blockingReason: string | null;
}

/** Resolves ordered composer `uploadIds` against the live Domain 11 upload table. */
export function resolveStagedUploads(
  uploadIds: readonly string[],
  byId: Readonly<Record<string, BlobUploadItem>>,
): BlobUploadItem[] {
  const out: BlobUploadItem[] = [];
  for (const id of uploadIds) {
    const item = byId[id];
    if (item) out.push(item);
  }
  return out;
}

/** Evaluates whether all staged attachments have finished uploading and may be dispatched. */
export function evaluateStagedAttachments(
  items: readonly BlobUploadItem[],
  expectedCount?: number,
): StagedAttachmentGate {
  const unresolvedCount = Math.max(0, (expectedCount ?? items.length) - items.length);
  const hasAttachments = items.length > 0 || unresolvedCount > 0;
  let hasPending = unresolvedCount > 0;
  let hasFailed = false;
  for (const item of items) {
    if (item.stage === 'preparing' || item.stage === 'uploading') {
      hasPending = true;
    } else if (item.stage === 'failed') {
      hasFailed = true;
    }
  }
  const allReady = !hasPending && !hasFailed;
  const blockingReason = hasFailed
    ? '存在上传失败的附件，请重试或移除'
    : hasPending
      ? '附件上传完成后即可发送'
      : null;
  return { hasAttachments, allReady, hasPending, hasFailed, blockingReason };
}
