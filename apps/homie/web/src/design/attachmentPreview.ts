import { createContext } from 'react';
import { toast } from 'sonner';
import { create } from 'zustand';
import { formatBridgeError, homieBridge, isTauriRuntime } from '@/bridge/client';
import { resolveFileMeta } from '@/design/fileMeta';

export const AttachmentSession = createContext<string | undefined>(undefined);

export type AttachmentPreviewKind = 'text' | 'image';

export interface AttachmentPreviewTarget {
  session: string;
  blobId: string;
  name: string;
  mime: string;
  presignedUrl?: string | null;
  thumbnail?: string;
  kind: AttachmentPreviewKind;
}

interface AttachmentPreviewState {
  active: AttachmentPreviewTarget | null;
  openPreview: (target: AttachmentPreviewTarget) => void;
  closePreview: () => void;
}

/**
 * Lightweight preview state shared between `MessageAttachments` and the single lazy-loaded
 * `AttachmentPreviewHost` mounted in `PanelSurface` (kept free of `streamdown` so `PetSurface`
 * never pulls markdown dependencies).
 */
export const useAttachmentPreviewStore = create<AttachmentPreviewState>((set) => ({
  active: null,
  openPreview: (target) => set({ active: target }),
  closePreview: () => set({ active: null }),
}));

const inFlightRefreshes = new Map<string, Promise<string | null>>();

/** Drop any visible preview and invalidate outstanding IPC replies on a machine change. */
export function clearAttachmentSession(): void {
  inFlightRefreshes.clear();
  useAttachmentPreviewStore.getState().closePreview();
}

/** Deduplicate one-shot media retries while keeping local grants from different sessions apart. */
export function refreshPresignedBlobUrl(
  session: string,
  blobId: string,
  src?: string | null,
): Promise<string | null> {
  if (!isTauriRuntime() || !session || !blobId) return Promise.resolve(null);
  let previousLocalHandle: string | undefined;
  if (src?.startsWith('om-blob://') || src?.startsWith('http://om-blob.localhost/')) {
    previousLocalHandle = new URL(src).searchParams.get('handle') ?? undefined;
    if (!previousLocalHandle) return Promise.resolve(null);
  }
  const key = `${session}:${blobId}:${previousLocalHandle ?? ''}`;
  const existing = inFlightRefreshes.get(key);
  if (existing) return existing;

  const request: Promise<string | null> = homieBridge
    .presignBlob({ session, blobId, forceRefresh: true, previousLocalHandle })
    .then((res) => (inFlightRefreshes.get(key) === request ? res.presignedUrl : null))
    .catch(() => null)
    .finally(() => {
      if (inFlightRefreshes.get(key) === request) inFlightRefreshes.delete(key);
    });
  inFlightRefreshes.set(key, request);
  return request;
}

/** Returns `true` when an attachment can render cleanly inside Homie's in-app document/code reader. */
export function isTextPreviewableAttachment(name: string, mime?: string | null): boolean {
  const { category } = resolveFileMeta(name, mime);
  return (
    category === 'markdown' || category === 'csv' || category === 'code' || category === 'text'
  );
}

/** Downloads a server blob directly into the user's configured download folder with a Finder reveal action. */
export async function triggerAttachmentDownload(input: {
  session: string;
  blobId: string;
  name?: string | null;
  mime?: string | null;
}): Promise<boolean> {
  try {
    const out = await homieBridge.downloadBlob({
      session: input.session,
      blobId: input.blobId,
      suggestedName: input.name ?? null,
      mime: input.mime ?? null,
    });
    toast.success(`已保存 ${out.fileName}`, {
      action: {
        label: '显示文件',
        onClick: () => {
          void homieBridge.revealPath(out.savedPath).catch((err) => {
            toast.error(formatBridgeError(err));
          });
        },
      },
    });
    return true;
  } catch (err) {
    toast.error(formatBridgeError(err));
    return false;
  }
}

/** Materializes a server blob in Homie's cache and opens it with the OS default application. */
export async function triggerAttachmentNativeOpen(input: {
  session: string;
  blobId: string;
  name?: string | null;
  mime?: string | null;
}): Promise<boolean> {
  try {
    await homieBridge.openBlobNative({
      session: input.session,
      blobId: input.blobId,
      suggestedName: input.name ?? null,
      mime: input.mime ?? null,
    });
    return true;
  } catch (err) {
    toast.error(formatBridgeError(err));
    return false;
  }
}
