import type { MouseEvent } from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { ChatPart } from '@/bridge/generated';
import { FileIcon } from '@/design/icons';

const TIME_DIVIDER_GAP_MS = 15 * 60 * 1000;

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

/** Shared multimodal attachment renderer (image, inline video, or downloadable file pill). */
export function renderAttachmentPart(
  msgId: string,
  part: Extract<ChatPart, { type: 'attachment' }>,
) {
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
