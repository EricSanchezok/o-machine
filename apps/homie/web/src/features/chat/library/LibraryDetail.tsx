import { type KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { ChatMessage, ConversationAttachment } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import {
  triggerAttachmentDownload,
  triggerAttachmentNativeOpen,
  useAttachmentPreviewStore,
} from '@/design/attachmentPreview';
import { BlobPhoto } from '@/design/BlobPhoto';
import { cn } from '@/design/cn';
import { resolveFileMeta } from '@/design/fileMeta';
import { fileBasename, formatDateTime } from '@/design/format';
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  ExportIcon,
  ExternalLinkIcon,
  PlusIcon,
} from '@/design/icons';
import { Button, Dialog, IconButton } from '@/design/primitives';

interface DetailProps {
  item: ConversationAttachment;
  items: ConversationAttachment[];
  continuation: {
    available: boolean;
    pending: boolean;
    failed: boolean;
    loadMore: () => void;
  };
  thumbnail?: string;
  select: (item: ConversationAttachment) => void;
  locate: (eventId: number) => boolean;
  dismiss: () => void;
  finalFocus: () => HTMLElement | null;
  close: () => void;
}

export function LibraryDetail({
  item,
  items,
  continuation,
  thumbnail,
  select,
  locate,
  dismiss,
  finalFocus,
  close,
}: DetailProps) {
  const { reference, mime, name, category } = item;
  const photo = category === 'photo';
  const filename = name ? fileBasename(name) : photo ? '图片' : '文件';
  const { Icon, iconClass, tileBgClass, extLabel, readable } = resolveFileMeta(filename, mime);
  const target = { name, mime, session: reference.session, blobId: reference.blobId };
  const [source, setSource] = useState<ChatMessage>();
  const [pending, setPending] = useState<'save' | 'stage' | 'open' | 'source'>();
  const activeAction = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => activeAction.current?.abort(), []);
  const attach = useHomieStore((s) => s.attachToChat);
  const photos = photo ? items.filter((i) => i.category === 'photo') : [];
  const position = photos.indexOf(item);
  const previous = photos[position - 1];
  const next = photos[position + 1];
  const retryPage = !next && continuation.failed;
  const text = !photo && readable;
  const busy = pending !== undefined;
  const navigation = useRef<HTMLFieldSetElement>(null);
  const preloadedCount = useRef(0);
  const advanceFrom = useRef<ConversationAttachment | null>(null);

  useEffect(() => {
    if (!photo || source || busy || continuation.pending) return;
    // Scan at most one batch per photo boundary, including a run of documents.
    if (advanceFrom.current === item) {
      advanceFrom.current = null;
      if (next) select(next);
      return;
    }
    if (
      continuation.available &&
      !continuation.failed &&
      position >= photos.length - 2 &&
      preloadedCount.current !== photos.length
    ) {
      preloadedCount.current = photos.length;
      continuation.loadMore();
    }
  }, [busy, continuation, item, next, photo, photos.length, position, select, source]);

  function move(direction: 'previous' | 'next') {
    // A clicked control can become disabled at either end of the album.
    navigation.current?.focus({ preventScroll: true });
    advanceFrom.current = null;
    const choice = direction === 'previous' ? previous : next;
    if (choice) {
      select(choice);
    } else if (direction === 'next' && continuation.available) {
      advanceFrom.current = item;
      if (!continuation.pending) continuation.loadMore();
    }
  }

  function handlePhotoKey(event: KeyboardEvent<HTMLDivElement>) {
    if (
      !photo ||
      busy ||
      source ||
      event.altKey ||
      event.ctrlKey ||
      event.metaKey ||
      event.nativeEvent.isComposing
    )
      return;
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
    event.preventDefault();
    event.stopPropagation();
    move(event.key === 'ArrowLeft' ? 'previous' : 'next');
  }

  async function act(action: NonNullable<typeof pending>) {
    if (activeAction.current) return;
    const actionScope = new AbortController();
    activeAction.current = actionScope;
    advanceFrom.current = null;
    setPending(action);
    try {
      switch (action) {
        case 'stage':
          if ((await attach(reference, actionScope.signal)) && !actionScope.signal.aborted) close();
          break;
        case 'save':
          await triggerAttachmentDownload(target);
          break;
        case 'open':
          if (text) {
            dismiss();
            useAttachmentPreviewStore
              .getState()
              .openPreview({ ...target, name: filename, kind: 'text' });
          } else {
            await triggerAttachmentNativeOpen(target);
          }
          break;
        case 'source': {
          const id = Number(reference.eventId);
          if (Number.isSafeInteger(id) && locate(id)) {
            close();
          } else {
            const message = await homieBridge.chatAttachmentSource(reference);
            if (!actionScope.signal.aborted) setSource(message);
          }
          break;
        }
      }
    } catch (error) {
      if (!actionScope.signal.aborted) toast.error(formatBridgeError(error));
    } finally {
      activeAction.current = null;
      if (!actionScope.signal.aborted) setPending(undefined);
    }
  }

  return (
    <Dialog
      open
      finalFocus={finalFocus}
      layer="elevated"
      onKeyDownCapture={handlePhotoKey}
      title={source ? '原消息' : filename}
      description={formatDateTime(item.createdAtMs)}
      onOpenChange={(open) => {
        if (!open) dismiss();
      }}
      className={photo && !source ? 'w-[min(680px,calc(100%-32px))]' : undefined}
      footer={
        <div className="flex w-full flex-wrap items-center justify-end gap-2">
          {source ? (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => setSource(undefined)}
              className="mr-auto"
            >
              <ArrowLeftIcon className="size-4" />
              返回资料
            </Button>
          ) : (
            <>
              <Button
                size="sm"
                variant="ghost"
                className="mr-auto"
                disabled={busy}
                onClick={() => void act('source')}
              >
                {pending === 'source' ? '正在查找…' : '查看原消息'}
              </Button>
              <IconButton
                label={pending === 'save' ? '正在保存…' : '保存到电脑'}
                disabled={busy}
                onClick={() => void act('save')}
              >
                <ExportIcon className="size-4" />
              </IconButton>
              <Button size="sm" disabled={busy} onClick={() => void act('open')}>
                {!text && <ExternalLinkIcon className="size-4" />}
                {pending === 'open' ? '正在打开…' : photo ? '打开原图' : text ? '阅读' : '打开文件'}
              </Button>
            </>
          )}
          <Button size="sm" variant="primary" disabled={busy} onClick={() => void act('stage')}>
            <PlusIcon className="size-4" />
            {pending === 'stage' ? '正在添加…' : '放入对话'}
          </Button>
        </div>
      }
    >
      {source ? (
        <div className="space-y-2 text-sm text-primary">
          <span className="text-xs text-muted">{source.role === 'user' ? '我' : '助手'}</span>
          <p className="select-text whitespace-pre-wrap break-words">
            {source.parts
              .filter((part) => part.type !== 'presentation')
              .map((part) =>
                part.type === 'text'
                  ? part.text
                  : `附件 · ${part.name ? fileBasename(part.name) : part.mime}`,
              )
              .join('\n')}
          </p>
        </div>
      ) : photo ? (
        <>
          <div className="relative h-[min(55vh,420px)] overflow-hidden rounded-md">
            <BlobPhoto
              key={`${reference.eventId}/${reference.partIndex}`}
              session={reference.session}
              blobId={reference.blobId}
              name={filename}
              size="viewer"
              thumbnail={thumbnail}
            />
          </div>
          {(photos.length > 1 || continuation.available) && (
            <fieldset
              ref={navigation}
              tabIndex={-1}
              aria-label="浏览照片"
              className="mt-3 flex items-center justify-center gap-4 text-xs text-muted outline-none"
            >
              <IconButton
                label="上一张"
                disabled={busy || !previous}
                onClick={() => move('previous')}
              >
                <ArrowLeftIcon className="size-4" />
              </IconButton>
              <span aria-live="polite">
                {position + 1} / {photos.length}
                {continuation.available ? '+' : ''}
              </span>
              <IconButton
                label={retryPage ? '重试加载' : '下一张'}
                className={retryPage ? 'w-auto px-3' : undefined}
                disabled={busy || (!next && !continuation.available)}
                onClick={() => move('next')}
              >
                {retryPage ? '重试加载' : <ArrowRightIcon className="size-4" />}
              </IconButton>
              {!next && continuation.pending && <span role="status">加载中…</span>}
            </fieldset>
          )}
        </>
      ) : (
        <div className={cn('flex flex-col items-center gap-3 rounded-lg py-10', tileBgClass)}>
          <Icon className={cn('size-14', iconClass)} />
          <span className="text-xs font-medium text-secondary">{extLabel}</span>
        </div>
      )}
    </Dialog>
  );
}
