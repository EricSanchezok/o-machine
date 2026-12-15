import { Tooltip } from '@base-ui/react/tooltip';
import { AnimatePresence, motion } from 'motion/react';
import { type ReactNode, useEffect, useRef, useState } from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { BlobUploadItem, ChatPart } from '@/bridge/generated';
import {
  isTextPreviewableAttachment,
  triggerAttachmentDownload,
  triggerAttachmentNativeOpen,
  useAttachmentPreviewStore,
} from '@/design/attachmentPreview';
import { cn } from '@/design/cn';
import { resolveFileMeta } from '@/design/fileMeta';
import { fileBasename, formatBytes } from '@/design/format';
import { CheckIcon, CloseIcon, ExportIcon, FileVideoIcon, RefreshIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';

const TIME_DIVIDER_GAP_MS = 5 * 60 * 1000;
const RING_RADIUS = 7.2;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;

const inFlightPresignRefresh = new Map<string, Promise<string | null>>();

/**
 * Deduplicated one-shot presigned URL refresher for expired inline media (`TTL = 240s`).
 * Concurrent `<img>`/`<video>` elements pointing at the same `blobId` share one IPC call.
 */
export function refreshPresignedBlobUrl(blobId: string): Promise<string | null> {
  if (!isTauriRuntime() || !blobId) {
    return Promise.resolve(null);
  }
  const existing = inFlightPresignRefresh.get(blobId);
  if (existing) {
    return existing;
  }
  const req = homieBridge
    .presignBlob({ blobId, forceRefresh: true })
    .then((res) => res.presignedUrl)
    .catch(() => null)
    .finally(() => {
      inFlightPresignRefresh.delete(blobId);
    });
  inFlightPresignRefresh.set(blobId, req);
  return req;
}

export interface ResilientBlobImageProps {
  blobId: string;
  initialSrc?: string | null;
  alt: string;
  className?: string;
  loading?: 'eager' | 'lazy';
  onResolvedSrc?: (url: string) => void;
  fallback?: ReactNode;
}

/**
 * Resilient `<img>` that transparently re-mints an expired short-lived `blob.presign` URL once
 * on load error (or on mount when opened without a pre-warmed URL).
 */
export function ResilientBlobImage({
  blobId,
  initialSrc,
  alt,
  className,
  loading = 'lazy',
  onResolvedSrc,
  fallback = null,
}: ResilientBlobImageProps) {
  const sourceKey = `${blobId}:${initialSrc ?? ''}`;
  const [override, setOverride] = useState<{
    key: string;
    src: string | null;
    failed: boolean;
  } | null>(null);
  const retriedKeyRef = useRef<string | null>(null);
  const onResolvedRef = useRef(onResolvedSrc);
  onResolvedRef.current = onResolvedSrc;

  const activeOverride = override?.key === sourceKey ? override : null;
  const src = activeOverride ? activeOverride.src : (initialSrc ?? null);
  const failed = activeOverride ? activeOverride.failed : false;

  useEffect(() => {
    if (src || !blobId || failed || retriedKeyRef.current === sourceKey) return;
    retriedKeyRef.current = sourceKey;
    let cancelled = false;
    void refreshPresignedBlobUrl(blobId).then((fresh) => {
      if (cancelled) return;
      setOverride({ key: sourceKey, src: fresh, failed: !fresh });
      if (fresh) {
        onResolvedRef.current?.(fresh);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [blobId, failed, sourceKey, src]);

  function handleError() {
    if (retriedKeyRef.current === sourceKey) {
      setOverride({ key: sourceKey, src: null, failed: true });
      return;
    }
    retriedKeyRef.current = sourceKey;
    void refreshPresignedBlobUrl(blobId).then((fresh) => {
      setOverride({ key: sourceKey, src: fresh, failed: !fresh });
      if (fresh) {
        onResolvedRef.current?.(fresh);
      }
    });
  }

  if (failed || !blobId) {
    return <>{fallback}</>;
  }
  if (!src) {
    return null;
  }

  return <img src={src} alt={alt} loading={loading} onError={handleError} className={className} />;
}

function ResilientBlobVideo({
  blobId,
  initialSrc,
  className,
}: {
  blobId: string;
  initialSrc: string;
  className?: string;
}) {
  const sourceKey = `${blobId}:${initialSrc}`;
  const [override, setOverride] = useState<{ key: string; src: string } | null>(null);
  const retriedKeyRef = useRef<string | null>(null);
  const src = override?.key === sourceKey ? override.src : initialSrc;

  function handleError() {
    if (retriedKeyRef.current === sourceKey) return;
    retriedKeyRef.current = sourceKey;
    void refreshPresignedBlobUrl(blobId).then((fresh) => {
      if (fresh) {
        setOverride({ key: sourceKey, src: fresh });
      }
    });
  }

  return (
    // biome-ignore lint/a11y/useMediaCaption: user-uploaded personal video attachments have no caption track
    <video
      src={src}
      controls
      preload="metadata"
      playsInline
      onError={handleError}
      className={className}
    />
  );
}

export type AttachmentChatPart = Extract<ChatPart, { type: 'attachment' }>;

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

function CircularUploadRing({
  progress = 0,
  indeterminate = false,
}: {
  progress?: number;
  indeterminate?: boolean;
}) {
  const clamped = Math.max(0.06, Math.min(1, progress));
  const dashOffset = RING_CIRCUMFERENCE * (1 - clamped);
  return (
    <svg
      viewBox="0 0 20 20"
      aria-hidden="true"
      className={cn('h-4.5 w-4.5', indeterminate ? 'animate-spin' : '-rotate-90')}
    >
      <circle
        cx="10"
        cy="10"
        r={RING_RADIUS}
        fill="none"
        stroke="currentColor"
        strokeWidth="2.1"
        className="text-hairline opacity-80"
      />
      <circle
        cx="10"
        cy="10"
        r={RING_RADIUS}
        fill="none"
        stroke="currentColor"
        strokeWidth="2.1"
        strokeLinecap="round"
        strokeDasharray={indeterminate ? '14 32' : RING_CIRCUMFERENCE}
        strokeDashoffset={indeterminate ? 0 : dashOffset}
        className="text-accent transition-[stroke-dashoffset] duration-150 ease-out"
      />
    </svg>
  );
}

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
  blobId: string;
  /** Optional presigned URL hint (used by image Lightbox when hydrating from generic card). */
  presignedUrl?: string | null;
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

/** Unified persisted file-type attachment card used across chat and Bot message streams. */
export function AttachmentFileCard({ name, mime, blobId, presignedUrl }: AttachmentFileCardProps) {
  const displayName = fileBasename(name);
  return (
    <MessageBlobFileCard
      blobId={blobId}
      displayName={displayName}
      mime={mime}
      presignedUrl={presignedUrl}
    />
  );
}

function formatStagedTooltip(item: BlobUploadItem, displayName: string): string {
  if (item.stage === 'preparing') {
    return `${displayName} · ${item.isImage ? '压缩中…' : '准备中…'}`;
  }
  if (item.stage === 'uploading') {
    return `${displayName} · 上传中 ${Math.round(item.progress * 100)}%`;
  }
  if (item.stage === 'failed') {
    return `${displayName} · 上传失败（点击重试）${item.error ? `：${item.error}` : ''}`;
  }
  const finalBytes = item.uploadedBytes ?? item.originalBytes;
  if (item.uploadedBytes !== null && item.uploadedBytes < item.originalBytes) {
    return `${displayName}（已压缩 ${formatBytes(item.originalBytes)} → ${formatBytes(item.uploadedBytes)}）`;
  }
  return `${displayName} · ${formatBytes(finalBytes)}`;
}

function StagedUploadCard({
  item,
  onRemove,
  onRetry,
  variant = 'default',
  tooltipSide = 'bottom',
}: {
  item: BlobUploadItem;
  onRemove: () => void;
  onRetry: () => void;
  variant?: 'default' | 'compact';
  tooltipSide?: 'top' | 'bottom';
}) {
  const displayName = fileBasename(item.name);
  const meta = resolveFileMeta(displayName, item.mime);
  const Icon = meta.Icon;
  const tooltipText = formatStagedTooltip(item, displayName);
  const showThumbnail =
    item.stage === 'ready' && item.mime.startsWith('image/') && Boolean(item.presignedUrl);

  if (variant === 'compact') {
    return (
      <Tooltip.Root>
        <Tooltip.Trigger
          render={
            <span
              className={cn(
                'group/file relative inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-sm homie-tactile transition-transform hover:scale-105',
                item.stage === 'failed' && 'bg-err-wash',
              )}
            >
              {item.stage === 'preparing' ? (
                <CircularUploadRing indeterminate />
              ) : item.stage === 'uploading' ? (
                <CircularUploadRing progress={item.progress} />
              ) : item.stage === 'failed' ? (
                <button
                  type="button"
                  aria-label={`重试上传 ${displayName}`}
                  onClick={onRetry}
                  className="flex h-full w-full cursor-pointer items-center justify-center rounded-sm text-err outline-none"
                >
                  <RefreshIcon weight="bold" className="h-3.5 w-3.5" />
                </button>
              ) : showThumbnail && item.presignedUrl ? (
                <img
                  src={item.presignedUrl}
                  alt={displayName}
                  className="h-full w-full rounded-sm object-cover"
                />
              ) : (
                <Icon className={cn('h-4 w-4', meta.iconClass)} />
              )}

              <button
                type="button"
                aria-label={`移除 ${displayName}`}
                onClick={(ev) => {
                  ev.stopPropagation();
                  onRemove();
                }}
                className="absolute -top-1 -right-1 flex h-3.5 w-3.5 cursor-pointer items-center justify-center rounded-pill bg-floating text-muted opacity-0 shadow-float transition-opacity outline-none group-hover/file:opacity-100 hover:text-primary"
              >
                <CloseIcon className="h-2.5 w-2.5" />
              </button>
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
            <Tooltip.Popup className="max-w-64 truncate rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float transition-[transform,opacity] duration-150 ease-out select-none data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
              {tooltipText}
            </Tooltip.Popup>
          </Tooltip.Positioner>
        </Tooltip.Portal>
      </Tooltip.Root>
    );
  }

  const subLabel =
    item.stage === 'preparing'
      ? item.isImage
        ? '压缩中…'
        : '准备中…'
      : item.stage === 'uploading'
        ? `上传中 ${Math.round(item.progress * 100)}%`
        : item.stage === 'failed'
          ? '上传失败 · 点此重试'
          : `${meta.extLabel} · ${formatBytes(item.uploadedBytes ?? item.originalBytes)}`;

  return (
    <span className="inline-block max-w-full">
      <span
        title={tooltipText}
        className={cn(
          'group/file inline-flex max-w-56 items-center gap-2 rounded-md py-1.5 pr-1.5 pl-2 text-left transition-colors',
          item.stage === 'failed'
            ? 'border border-err/25 bg-err-wash/55'
            : 'bg-wash hover:bg-wash-hover',
        )}
      >
        {item.stage === 'failed' ? (
          <button
            type="button"
            onClick={onRetry}
            aria-label={`重试上传 ${displayName}`}
            className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 text-left outline-none"
          >
            <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-sm bg-err-wash text-err">
              <RefreshIcon weight="bold" className="h-3.5 w-3.5" />
            </span>
            <span className="flex min-w-0 flex-1 flex-col">
              <span className="truncate text-xs leading-tight font-medium text-primary">
                {displayName}
              </span>
              <span className="truncate text-2xs leading-tight text-err">{subLabel}</span>
            </span>
          </button>
        ) : (
          <>
            {item.stage === 'preparing' ? (
              <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-sm bg-elevated/85">
                <CircularUploadRing indeterminate />
              </span>
            ) : item.stage === 'uploading' ? (
              <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-sm bg-elevated/85">
                <CircularUploadRing progress={item.progress} />
              </span>
            ) : showThumbnail && item.presignedUrl ? (
              <img
                src={item.presignedUrl}
                alt={displayName}
                className="h-7 w-7 shrink-0 rounded-sm object-cover"
              />
            ) : (
              <span
                className={cn(
                  'flex h-7 w-7 shrink-0 items-center justify-center rounded-sm',
                  meta.tileBgClass,
                )}
              >
                <Icon className={cn('h-4 w-4', meta.iconClass)} />
              </span>
            )}
            <span className="flex min-w-0 flex-1 flex-col">
              <span className="truncate text-xs leading-tight font-medium text-primary">
                {displayName}
              </span>
              <span
                className={cn(
                  'truncate text-2xs leading-tight tabular-nums',
                  item.stage === 'uploading' ? 'text-accent' : 'text-muted',
                )}
              >
                {subLabel}
              </span>
            </span>
          </>
        )}

        <button
          type="button"
          aria-label={`移除 ${displayName}`}
          onClick={onRemove}
          className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-pill text-muted opacity-70 transition-all outline-none group-hover/file:opacity-100 hover:bg-wash-hover hover:text-primary"
        >
          <CloseIcon className="h-3 w-3" />
        </button>
      </span>
    </span>
  );
}

export interface ComposerAttachmentStripProps {
  items: readonly BlobUploadItem[];
  onRemove: (uploadId: string) => void;
  onRetry: (uploadId: string) => void;
  variant?: 'default' | 'compact';
  maxVisible?: number;
  tooltipSide?: 'top' | 'bottom';
  className?: string;
}

/** Shared staged-attachment strip above `ChatComposer`, `BotComposer`, and `PetMiniComposer`. */
export function ComposerAttachmentStrip({
  items,
  onRemove,
  onRetry,
  variant = 'default',
  maxVisible,
  tooltipSide = 'bottom',
  className,
}: ComposerAttachmentStripProps) {
  const visibleItems = maxVisible !== undefined ? items.slice(0, maxVisible) : items;
  const hiddenItems = maxVisible !== undefined ? items.slice(maxVisible) : [];
  const hiddenGate = evaluateStagedAttachments(hiddenItems);
  const hiddenSummary = hiddenItems.map((it) => fileBasename(it.name)).join(' · ');

  return (
    <AnimatePresence initial={false}>
      {items.length > 0 ? (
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
          {visibleItems.map((item) => (
            <StagedUploadCard
              key={item.uploadId}
              item={item}
              variant={variant}
              tooltipSide={tooltipSide}
              onRemove={() => onRemove(item.uploadId)}
              onRetry={() => onRetry(item.uploadId)}
            />
          ))}
          {hiddenItems.length > 0 ? (
            <Tooltip.Root>
              <Tooltip.Trigger
                render={
                  <span
                    className={cn(
                      'homie-tactile inline-flex h-7 min-w-7 shrink-0 items-center justify-center rounded-sm px-1.5 text-2xs font-medium select-none',
                      hiddenGate.hasFailed
                        ? 'text-err'
                        : hiddenGate.hasPending
                          ? 'text-accent'
                          : 'text-muted',
                    )}
                  >
                    +{hiddenItems.length}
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
                  <Tooltip.Popup className="max-w-64 truncate rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float transition-[transform,opacity] duration-150 ease-out select-none data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
                    {hiddenSummary}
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
          <ResilientBlobImage
            blobId={singleImage.blobId}
            initialSrc={singleImage.presignedUrl}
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
              <ResilientBlobImage
                blobId={img.blobId}
                initialSrc={img.presignedUrl}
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
          <ResilientBlobVideo
            blobId={vid.blobId}
            initialSrc={vid.presignedUrl}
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
