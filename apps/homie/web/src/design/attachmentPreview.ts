import { toast } from 'sonner';
import { create } from 'zustand';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { resolveFileMeta } from '@/design/fileMeta';

export type AttachmentPreviewKind = 'text' | 'image';

export interface AttachmentPreviewTarget {
  blobId: string;
  name: string;
  mime: string;
  presignedUrl?: string | null;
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

/** Returns `true` when an attachment can render cleanly inside Homie's in-app document/code reader. */
export function isTextPreviewableAttachment(name: string, mime?: string | null): boolean {
  const { category } = resolveFileMeta(name, mime);
  return (
    category === 'markdown' || category === 'csv' || category === 'code' || category === 'text'
  );
}

/** Downloads a server blob directly into the user's configured download folder with a Finder reveal action. */
export async function triggerAttachmentDownload(input: {
  blobId: string;
  name?: string | null;
  mime?: string | null;
}): Promise<boolean> {
  try {
    const out = await homieBridge.downloadBlob({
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
  blobId: string;
  name?: string | null;
  mime?: string | null;
}): Promise<boolean> {
  try {
    await homieBridge.openBlobNative({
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
