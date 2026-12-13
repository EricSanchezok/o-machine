import { Tooltip } from '@base-ui/react/tooltip';
import { AnimatePresence, motion } from 'motion/react';
import type { MouseEvent } from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { ChatPart } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { resolveFileMeta } from '@/design/fileMeta';
import { fileBasename } from '@/design/format';
import { CloseIcon, FileIcon, FileVideoIcon } from '@/design/icons';
import { SPRING_FLUID } from '@/design/motion';

const TIME_DIVIDER_GAP_MS = 15 * 60 * 1000;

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

/** Returns `true` when a time divider should appear between two adjacent messages. */
export function shouldShowTimeDivider(
  prevTimestampMs: number | undefined,
  currentTimestampMs: number,
): boolean {
  if (prevTimestampMs === undefined) return false;
  if (currentTimestampMs <= 0 || prevTimestampMs <= 0) return false;
  if (currentTimestampMs - prevTimestampMs >= TIME_DIVIDER_GAP_MS) return true;
  return !isSameCalendarDay(new Date(prevTimestampMs), new Date(currentTimestampMs));
}

export function handleExternalLinkClick(url: string, ev: MouseEvent<HTMLAnchorElement>) {
  if (isTauriRuntime() && /^https?:\/\//i.test(url)) {
    ev.preventDefault();
    void homieBridge.openExternalUrl(url);
  }
}

export interface AttachmentFileCardProps {
  /** Display filename (or path basename). */
  name: string;
  /** Optional MIME hint when filename lacks a known extension. */
  mime?: string | null;
  /** Optional click-through presigned URL (message history mode). */
  href?: string | null;
  /** Optional remove handler (composer staged mode). */
  onRemove?: () => void;
  /** `default` 2-line compact card (Panel composers & User messages) vs `compact` icon tile (Pet bar). */
  variant?: 'default' | 'compact';
  /** Preferred hover tooltip side for `compact` icon-only tiles. */
  tooltipSide?: 'top' | 'bottom';
}

/** Unified file-type attachment card shared across all composers and User message streams. */
export function AttachmentFileCard({
  name,
  mime,
  href,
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

  const cardInner = (
    <span
      title={displayName}
      className={cn(
        'group/file inline-flex max-w-52 items-center gap-2 rounded-md bg-wash py-1.5 pr-2.5 pl-2 text-left transition-colors',
        (href || onRemove) && 'hover:bg-wash-hover',
        onRemove && 'pr-1.5',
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
  );

  if (href) {
    return (
      <a
        href={href}
        target="_blank"
        rel="noreferrer"
        onClick={(ev) => handleExternalLinkClick(href, ev)}
        className="inline-block max-w-full outline-none"
      >
        {cardInner}
      </a>
    );
  }

  return <span className="inline-block max-w-full">{cardInner}</span>;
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

export interface UserAttachmentGroupProps {
  msgId: string;
  parts: readonly AttachmentChatPart[];
  align?: 'start' | 'end';
}

/**
 * Renders User message attachments cleanly outside the collapsible text block:
 * - Ready images form a clean thumbnail (1 image) or compact 2-column grid (2+ images).
 * - Ready videos render inline controls with semantic video iconography.
 * - Non-media files (and hydrating blobs) render unified `AttachmentFileCard` chips.
 */
export function UserAttachmentGroup({ msgId, parts, align = 'end' }: UserAttachmentGroupProps) {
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
        <a
          key={`${msgId}-img-${singleImage.blobId}`}
          href={singleImage.presignedUrl}
          target="_blank"
          rel="noreferrer"
          onClick={(ev) => handleExternalLinkClick(singleImage.presignedUrl, ev)}
          className="block overflow-hidden rounded-md shadow-float transition-opacity outline-none hover:opacity-90"
        >
          <img
            src={singleImage.presignedUrl}
            alt={singleImage.name ?? 'attachment'}
            loading="lazy"
            className="max-h-56 max-w-64 rounded-md object-cover"
          />
        </a>
      ) : null}

      {images.length > 1 ? (
        <div className="grid max-w-72 grid-cols-2 gap-1.5">
          {images.map((img) => (
            <a
              key={`${msgId}-img-${img.blobId}`}
              href={img.presignedUrl}
              target="_blank"
              rel="noreferrer"
              onClick={(ev) => handleExternalLinkClick(img.presignedUrl, ev)}
              className="block overflow-hidden rounded-md shadow-float transition-opacity outline-none hover:opacity-90"
            >
              <img
                src={img.presignedUrl}
                alt={img.name ?? 'attachment'}
                loading="lazy"
                className="h-32 w-32 rounded-md object-cover"
              />
            </a>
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
          {vid.name ? (
            <a
              href={vid.presignedUrl}
              target="_blank"
              rel="noreferrer"
              onClick={(ev) => handleExternalLinkClick(vid.presignedUrl, ev)}
              className="inline-flex max-w-full items-center gap-1 text-2xs text-muted transition-colors outline-none hover:text-secondary"
            >
              <FileVideoIcon className="h-3 w-3 shrink-0 text-chart-5" />
              <span className="truncate">{vid.name}</span>
            </a>
          ) : null}
        </div>
      ))}

      {files.length > 0 ? (
        <div className={cn('flex max-w-full flex-wrap gap-1.5', align === 'end' && 'justify-end')}>
          {files.map((file) => (
            <AttachmentFileCard
              key={`${msgId}-file-${file.blobId}`}
              name={file.name ?? file.blobId.slice(0, 14)}
              mime={file.mime}
              href={file.presignedUrl}
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}

/** Assistant multimodal attachment renderer (kept untouched while User attachments use `UserAttachmentGroup`). */
export function renderAttachmentPart(msgId: string, part: AttachmentChatPart) {
  const isImage = part.mime.startsWith('image/') && Boolean(part.presignedUrl);
  if (isImage && part.presignedUrl) {
    const url = part.presignedUrl;
    return (
      <a
        key={`${msgId}-img-${part.blobId}`}
        href={url}
        target="_blank"
        rel="noreferrer"
        onClick={(ev) => handleExternalLinkClick(url, ev)}
        className="block overflow-hidden rounded-md shadow-float transition-opacity hover:opacity-90"
      >
        <img
          src={url}
          alt={part.name ?? 'attachment'}
          loading="lazy"
          className="max-h-56 max-w-full rounded-md object-cover"
        />
      </a>
    );
  }

  const isVideo = part.mime.startsWith('video/') && Boolean(part.presignedUrl);
  if (isVideo && part.presignedUrl) {
    const url = part.presignedUrl;
    return (
      <div key={`${msgId}-vid-${part.blobId}`} className="space-y-1">
        {/* biome-ignore lint/a11y/useMediaCaption: user-uploaded personal video attachments have no caption track */}
        <video
          src={url}
          controls
          preload="metadata"
          playsInline
          className="max-h-56 max-w-full rounded-md bg-wash shadow-float"
        />
        {part.name ? (
          <a
            href={url}
            target="_blank"
            rel="noreferrer"
            onClick={(ev) => handleExternalLinkClick(url, ev)}
            className="inline-flex max-w-full items-center gap-1 text-2xs text-muted transition-colors hover:text-secondary"
          >
            <FileIcon className="h-3 w-3 shrink-0" />
            <span className="truncate">{part.name}</span>
          </a>
        ) : null}
      </div>
    );
  }

  const label = part.name ?? part.blobId.slice(0, 14);
  const content = (
    <span className="inline-flex items-center gap-1.5 rounded-pill bg-wash px-3 py-1 text-xs text-secondary">
      <FileIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
      <span className="max-w-48 truncate">{label}</span>
    </span>
  );

  if (part.presignedUrl) {
    const url = part.presignedUrl;
    return (
      <a
        key={`${msgId}-file-${part.blobId}`}
        href={url}
        target="_blank"
        rel="noreferrer"
        onClick={(ev) => handleExternalLinkClick(url, ev)}
        className="inline-block transition-opacity hover:opacity-80"
      >
        {content}
      </a>
    );
  }

  return <span key={`${msgId}-file-${part.blobId}`}>{content}</span>;
}
