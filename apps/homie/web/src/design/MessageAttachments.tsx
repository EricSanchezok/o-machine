import { Tooltip } from '@base-ui/react/tooltip';
import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useRef, useState } from 'react';
import type { ChatPart } from '@/bridge/generated';
import {
  isTextPreviewableAttachment,
  triggerAttachmentDownload,
  triggerAttachmentNativeOpen,
  useAttachmentPreviewStore,
} from '@/design/attachmentPreview';
import { cn } from '@/design/cn';
import { resolveFileMeta } from '@/design/fileMeta';
import { fileBasename } from '@/design/format';
import { CheckIcon, CloseIcon, ExportIcon, FileVideoIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';

const TIME_DIVIDER_GAP_MS = 5 * 60 * 1000;

export type AttachmentChatPart = Extract<ChatPart, { type: 'attachment' }>;

function isSameCalendarDay(a: Date, b: Date): boolean {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

/** Formats a calm IM-style time divider (`14:30`, `昨天 09:15`, `12月10日 20:00`). */
export function formatTimeDivider(timestampMs: number): string {
  const date = new Date(timestampMs);
  const now = new Date();
  const hh = String(date.getHours()).padStart(2, '0');
  const mm = String(date.getMinutes()).padStart(2, '0');
  const hm = `${hh}:${mm}`;

  if (isSameCalendarDay(date, now)) {
    return hm;
  }
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  if (isSameCalendarDay(date, yesterday)) {
    return `昨天 ${hm}`;
  }
  if (date.getFullYear() === now.getFullYear()) {
    return `${date.getMonth() + 1}月${date.getDate()}日 ${hm}`;
  }
  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()} ${hm}`;
}

/** Returns `true` when a time divider should appear above a message (first message or >= 5m / day gap). */
export function shouldShowTimeDivider(
  prevTimestampMs: number | undefined,
  currentTimestampMs: number,
): boolean {
  if (currentTimestampMs <= 0) return false;
  if (prevTimestampMs === undefined) return true;
  if (prevTimestampMs <= 0) return false;
  if (currentTimestampMs - prevTimestampMs >= TIME_DIVIDER_GAP_MS) return true;
  return !isSameCalendarDay(new Date(prevTimestampMs), new Date(currentTimestampMs));
}

export interface AttachmentFileCardProps {
  /** Display filename (or path basename). */
  name: string;
  /** Optional MIME hint when filename lacks a known extension. */
  mime?: string | null;
  /** Content-addressed server blob ID when rendered in message history (enables preview & download). */
  blobId?: string | null;
  /** Optional presigned URL hint (used by image Lightbox when hydrating from generic card). */
  presignedUrl?: string | null;
  /** Optional remove handler (composer staged mode). */
  onRemove?: () => void;
  /** `default` 2-line card (Panel composers & messages) vs `compact` icon tile (Pet bar). */
  variant?: 'default' | 'compact';
  /** Preferred hover tooltip side for `compact` icon-only tiles. */
  tooltipSide?: 'top' | 'bottom';
}

function MessageBlobFileCard({
  blobId,
  displayName,
  mime,
  presignedUrl,
}: {
  blobId: string;
  displayName: string;
  mime?: string | null;
  presignedUrl?: string | null;
}) {
  const openPreview = useAttachmentPreviewStore((s) => s.openPreview);
  const meta = resolveFileMeta(displayName, mime);
  const Icon = meta.Icon;
  const previewable = isTextPreviewableAttachment(displayName, mime);
  const [opening, setOpening] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [justSaved, setJustSaved] = useState(false);
  const savedTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (savedTimerRef.current !== null) {
        window.clearTimeout(savedTimerRef.current);
      }
    };
  }, []);

  async function handlePrimaryClick() {
    if (previewable) {
      openPreview({
        blobId,
        name: displayName,
        mime: mime ?? 'text/plain',
        presignedUrl,
        kind: 'text',
      });
      return;
    }
    if (opening) return;
    setOpening(true);
    await triggerAttachmentNativeOpen({ blobId, name: displayName, mime });
    setOpening(false);
  }

  async function handleDownloadClick() {
    if (downloading) return;
    setDownloading(true);
    const ok = await triggerAttachmentDownload({ blobId, name: displayName, mime });
    setDownloading(false);
    if (ok) {
      setJustSaved(true);
      if (savedTimerRef.current !== null) {
        window.clearTimeout(savedTimerRef.current);
      }
      savedTimerRef.current = window.setTimeout(() => {
        savedTimerRef.current = null;
        setJustSaved(false);
      }, 1500);
    }
  }

  return (
    <div
      title={displayName}
      className="group/file inline-flex min-w-44 max-w-72 items-center rounded-md border border-hairline bg-elevated/85 transition-colors hover:bg-elevated"
    >
      <button
        type="button"
        disabled={opening}
        onClick={() => void handlePrimaryClick()}
        aria-label={previewable ? `预览 ${displayName}` : `打开 ${displayName}`}
        className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 py-2 pr-1.5 pl-2.5 text-left outline-none disabled:cursor-wait"
      >
        <span
          className={cn(
            'flex h-8 w-8 shrink-0 items-center justify-center rounded-sm',
            meta.tileBgClass,
          )}
        >
          <Icon className={cn('h-4 w-4', meta.iconClass)} />
        </span>
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="truncate text-xs leading-tight font-medium text-primary">
            {displayName}
          </span>
          <span className="truncate text-2xs leading-tight text-muted">
            {opening ? '正在打开…' : meta.extLabel}
          </span>
        </span>
      </button>

      <motion.button
        type="button"
        whileTap={{ scale: 0.88 }}
        transition={SPRING_SNAPPY}
        disabled={downloading}
        aria-label={`下载 ${displayName}`}
        title="下载"
        onClick={() => void handleDownloadClick()}
        className="mr-1.5 flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-wash hover:text-primary disabled:opacity-45"
      >
        {justSaved ? (
          <CheckIcon className="h-3.5 w-3.5 text-ok" />
        ) : (
          <ExportIcon className="h-3.5 w-3.5" />
        )}
      </motion.button>
    </div>
  );
}

/** Unified file-type attachment card shared across composers and message streams. */
export function AttachmentFileCard({
  name,
  mime,
  blobId,
  presignedUrl,
  onRemove,
  variant = 'default',
  tooltipSide = 'bottom',
}: AttachmentFileCardProps) {
  const displayName = fileBasename(name);
  const meta = resolveFileMeta(displayName, mime);
  const Icon = meta.Icon;

  if (variant === 'compact') {
    return (
      <Tooltip.Root>
        <Tooltip.Trigger
          render={
            <span className="group/file relative inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-sm homie-tactile transition-transform hover:scale-105">
              <Icon className={cn('h-4 w-4', meta.iconClass)} />
              {onRemove ? (
                <button
                  type="button"
                  aria-label={`移除 ${displayName}`}
                  onClick={onRemove}
                  className="absolute -top-1 -right-1 flex h-3.5 w-3.5 cursor-pointer items-center justify-center rounded-pill bg-floating text-muted opacity-0 shadow-float transition-opacity outline-none group-hover/file:opacity-100 hover:text-primary"
                >
                  <CloseIcon className="h-2.5 w-2.5" />
                </button>
              ) : null}
            </span>
          }
        />
        <Tooltip.Portal>
          <Tooltip.Positioner
            side={tooltipSide}
            sideOffset={6}
            collisionPadding={8}
            className="z-70"
          >
            <Tooltip.Popup className="max-w-56 truncate rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float transition-[transform,opacity] duration-150 ease-out select-none data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
              {displayName}
            </Tooltip.Popup>
          </Tooltip.Positioner>
        </Tooltip.Portal>
      </Tooltip.Root>
    );
  }

  if (blobId && !onRemove) {
    return (
      <MessageBlobFileCard
        blobId={blobId}
        displayName={displayName}
        mime={mime}
        presignedUrl={presignedUrl}
      />
    );
  }

  return (
    <span className="inline-block max-w-full">
      <span
        title={displayName}
        className={cn(
          'group/file inline-flex max-w-52 items-center gap-2 rounded-md bg-wash py-1.5 pr-2.5 pl-2 text-left transition-colors',
          onRemove && 'pr-1.5 hover:bg-wash-hover',
        )}
      >
        <span
          className={cn(
            'flex h-7 w-7 shrink-0 items-center justify-center rounded-sm',
            meta.tileBgClass,
          )}
        >
          <Icon className={cn('h-4 w-4', meta.iconClass)} />
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-xs leading-tight font-medium text-primary">
            {displayName}
          </span>
          <span className="text-2xs leading-tight text-muted">{meta.extLabel}</span>
        </span>
        {onRemove ? (
          <button
            type="button"
            aria-label="移除附件"
            onClick={onRemove}
            className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-pill text-muted opacity-70 transition-all outline-none group-hover/file:opacity-100 hover:bg-wash-hover hover:text-primary"
          >
            <CloseIcon className="h-3 w-3" />
          </button>
        ) : null}
      </span>
    </span>
  );
}

export interface ComposerAttachmentStripProps {
  paths: readonly string[];
  onRemove: (filePath: string) => void;
  variant?: 'default' | 'compact';
  maxVisible?: number;
  tooltipSide?: 'top' | 'bottom';
  className?: string;
}

/** Shared staged-attachment strip above `ChatComposer`, `BotComposer`, and `PetMiniComposer`. */
export function ComposerAttachmentStrip({
  paths,
  onRemove,
  variant = 'default',
  maxVisible,
  tooltipSide = 'bottom',
  className,
}: ComposerAttachmentStripProps) {
  const visiblePaths = maxVisible !== undefined ? paths.slice(0, maxVisible) : paths;
  const hiddenPaths = maxVisible !== undefined ? paths.slice(maxVisible) : [];
  const hiddenNames = hiddenPaths.map(fileBasename).join(' · ');

  return (
    <AnimatePresence initial={false}>
      {paths.length > 0 ? (
        <motion.div
          key={`composer-attachments-${variant}`}
          initial={{ opacity: 0, y: variant === 'compact' ? 4 : 6 }}
          animate={{ opacity: 1, y: 0 }}
          exit={{ opacity: 0, y: variant === 'compact' ? 4 : 6 }}
          transition={SPRING_FLUID}
          className={cn(
            variant === 'compact'
              ? 'flex flex-nowrap items-center justify-center gap-1.5 px-1 pt-1'
              : 'mb-2 flex flex-wrap gap-1.5 px-1',
            className,
          )}
        >
          {visiblePaths.map((filePath) => (
            <AttachmentFileCard
              key={filePath}
              name={filePath}
              variant={variant}
              tooltipSide={tooltipSide}
              onRemove={() => onRemove(filePath)}
            />
          ))}
          {hiddenPaths.length > 0 ? (
            <Tooltip.Root>
              <Tooltip.Trigger
                render={
                  <span className="homie-tactile inline-flex h-7 min-w-7 shrink-0 items-center justify-center rounded-sm px-1.5 text-2xs font-medium text-muted select-none">
                    +{hiddenPaths.length}
                  </span>
                }
              />
              <Tooltip.Portal>
                <Tooltip.Positioner
                  side={tooltipSide}
                  sideOffset={6}
                  collisionPadding={8}
                  className="z-70"
                >
                  <Tooltip.Popup className="max-w-56 truncate rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float transition-[transform,opacity] duration-150 ease-out select-none data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
                    {hiddenNames}
                  </Tooltip.Popup>
                </Tooltip.Positioner>
              </Tooltip.Portal>
            </Tooltip.Root>
          ) : null}
        </motion.div>
      ) : null}
    </AnimatePresence>
  );
}

export interface MessageAttachmentGroupProps {
  msgId: string;
  parts: readonly AttachmentChatPart[];
  align?: 'start' | 'end';
}

/**
 * Renders message attachments cleanly outside text blocks for both User and Assistant turns:
 * - Ready images open Homie's in-app Lightbox (`1` image thumbnail or compact 2-column grid).
 * - Ready videos render inline controls with Chrome-style instant download on the footer button.
 * - Non-media files render interactive `AttachmentFileCard` chips (click = smart open, `↓` = instant download).
 */
export function MessageAttachmentGroup({
  msgId,
  parts,
  align = 'end',
}: MessageAttachmentGroupProps) {
  const openPreview = useAttachmentPreviewStore((s) => s.openPreview);

  if (parts.length === 0) return null;

  const images: (AttachmentChatPart & { presignedUrl: string })[] = [];
  const videos: (AttachmentChatPart & { presignedUrl: string })[] = [];
  const files: AttachmentChatPart[] = [];

  for (const part of parts) {
    if (part.mime.startsWith('image/') && part.presignedUrl) {
      images.push({ ...part, presignedUrl: part.presignedUrl });
    } else if (part.mime.startsWith('video/') && part.presignedUrl) {
      videos.push({ ...part, presignedUrl: part.presignedUrl });
    } else {
      files.push(part);
    }
  }

  const singleImage = images.length === 1 ? (images[0] ?? null) : null;

  return (
    <div
      className={cn(
        'flex max-w-full flex-col gap-1.5',
        align === 'end' ? 'items-end' : 'items-start',
      )}
    >
      {singleImage ? (
        <button
          key={`${msgId}-img-${singleImage.blobId}`}
          type="button"
          aria-label={`预览 ${singleImage.name ?? '图片'}`}
          onClick={() =>
            openPreview({
              blobId: singleImage.blobId,
              name: singleImage.name ?? '图片',
              mime: singleImage.mime,
              presignedUrl: singleImage.presignedUrl,
              kind: 'image',
            })
          }
          className="block cursor-pointer overflow-hidden rounded-md shadow-float transition-opacity outline-none hover:opacity-92"
        >
          <img
            src={singleImage.presignedUrl}
            alt={singleImage.name ?? 'attachment'}
            loading="lazy"
            className="max-h-56 max-w-64 rounded-md object-cover"
          />
        </button>
      ) : null}

      {images.length > 1 ? (
        <div className="grid max-w-72 grid-cols-2 gap-1.5">
          {images.map((img) => (
            <button
              key={`${msgId}-img-${img.blobId}`}
              type="button"
              aria-label={`预览 ${img.name ?? '图片'}`}
              onClick={() =>
                openPreview({
                  blobId: img.blobId,
                  name: img.name ?? '图片',
                  mime: img.mime,
                  presignedUrl: img.presignedUrl,
                  kind: 'image',
                })
              }
              className="block cursor-pointer overflow-hidden rounded-md shadow-float transition-opacity outline-none hover:opacity-92"
            >
              <img
                src={img.presignedUrl}
                alt={img.name ?? 'attachment'}
                loading="lazy"
                className="h-32 w-32 rounded-md object-cover"
              />
            </button>
          ))}
        </div>
      ) : null}

      {videos.map((vid) => (
        <div
          key={`${msgId}-vid-${vid.blobId}`}
          className={cn('flex max-w-full flex-col gap-1', align === 'end' && 'items-end')}
        >
          {/* biome-ignore lint/a11y/useMediaCaption: user-uploaded personal video attachments have no caption track */}
          <video
            src={vid.presignedUrl}
            controls
            preload="metadata"
            playsInline
            className="max-h-56 max-w-full rounded-md bg-wash shadow-float"
          />
          <button
            type="button"
            onClick={() =>
              void triggerAttachmentDownload({
                blobId: vid.blobId,
                name: vid.name,
                mime: vid.mime,
              })
            }
            className="inline-flex max-w-full cursor-pointer items-center gap-1.5 text-2xs text-muted transition-colors outline-none hover:text-primary"
          >
            <FileVideoIcon className="h-3 w-3 shrink-0 text-chart-5" />
            <span className="truncate">{vid.name ?? '下载视频'}</span>
            <ExportIcon className="h-3 w-3 shrink-0" />
          </button>
        </div>
      ))}

      {files.length > 0 ? (
        <div className={cn('flex max-w-full flex-wrap gap-1.5', align === 'end' && 'justify-end')}>
          {files.map((file) => (
            <AttachmentFileCard
              key={`${msgId}-file-${file.blobId}`}
              blobId={file.blobId}
              name={file.name ?? file.blobId.slice(0, 14)}
              mime={file.mime}
              presignedUrl={file.presignedUrl}
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}
