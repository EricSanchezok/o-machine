import { useRef, useState } from 'react';
import type { ConversationAttachment } from '@/bridge/generated';
import { BlobPhoto } from '@/design/BlobPhoto';
import { cn } from '@/design/cn';
import { resolveFileMeta } from '@/design/fileMeta';
import { fileBasename, formatDateTime } from '@/design/format';
import { SearchIcon } from '@/design/icons';
import { Button, Dialog, FilterChips, Input } from '@/design/primitives';
import { LibraryDetail } from './LibraryDetail';
import { filters, type LibraryFilter, useAttachmentSearch } from './useAttachmentSearch';

interface LibraryProps {
  session: string;
  close: () => void;
  locate: (eventId: number) => boolean;
}

export function AttachmentLibrary(props: LibraryProps) {
  const [filter, setFilter] = useState<LibraryFilter>('all');
  const [text, setText] = useState('');
  const search = text.trim();
  return (
    <Dialog
      open
      variant="sheet"
      title="资料空间"
      onOpenChange={(open) => {
        if (!open) props.close();
      }}
      headerExtra={
        <div className="space-y-3">
          <div className="relative">
            <SearchIcon className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted" />
            <Input
              type="search"
              value={text}
              maxLength={256}
              onChange={(event) => setText(event.target.value)}
              placeholder="搜索文件名或消息内容"
              aria-label="搜索资料空间"
              className="rounded-pill pl-9"
            />
          </div>
          <FilterChips value={filter} onValueChange={setFilter} options={filters} />
        </div>
      }
    >
      <LibraryResults
        key={JSON.stringify([filter, search])}
        {...props}
        filter={filter}
        search={search}
      />
    </Dialog>
  );
}

function LibraryResults({
  filter,
  search,
  ...props
}: LibraryProps & { filter: LibraryFilter; search: string }) {
  const { items, next, pending, failed, loadMore } = useAttachmentSearch(
    props.session,
    filter,
    search,
  );
  const [selected, setSelected] = useState<ConversationAttachment>();
  const [thumbnail, setThumbnail] = useState<string>();
  const tiles = useRef(new Map<ConversationAttachment, HTMLButtonElement>());
  function select(item: ConversationAttachment) {
    const img = tiles.current.get(item)?.querySelector('img');
    setThumbnail(img?.naturalWidth ? img.currentSrc : undefined);
    setSelected(item);
  }
  const list = filter === 'document' || filter === 'other';
  const photos = filter === 'photo';
  return (
    <>
      <div
        className={cn(
          'grid',
          list ? 'gap-1' : photos ? 'grid-cols-3 gap-1.5' : 'grid-cols-2 gap-3',
        )}
      >
        {items.map((item) => {
          const { reference, category, name, mime } = item;
          const filename = name ? fileBasename(name) : category === 'photo' ? '图片' : '文件';
          const { Icon, iconClass, tileBgClass, extLabel } = resolveFileMeta(filename, mime);
          const date = formatDateTime(item.createdAtMs);
          return (
            <button
              type="button"
              key={`${reference.eventId}/${reference.partIndex}`}
              title={`${filename} · ${date}`}
              aria-label={`预览 ${filename}`}
              ref={(node) => {
                if (node) tiles.current.set(item, node);
                else tiles.current.delete(item);
              }}
              onClick={() => select(item)}
              className={cn(
                'relative flex min-w-0 cursor-pointer overflow-hidden text-left outline-none transition-colors focus-visible:bg-wash-hover hover:bg-wash-hover',
                list
                  ? 'items-center gap-3 rounded-md px-2 py-2.5'
                  : 'aspect-square flex-col rounded-lg bg-floating shadow-float hover:brightness-95',
              )}
            >
              {category === 'photo' ? (
                <BlobPhoto
                  session={reference.session}
                  blobId={reference.blobId}
                  name={filename}
                  size="thumbnail"
                />
              ) : (
                <>
                  <span
                    className={cn(
                      'flex shrink-0 items-center justify-center',
                      list ? 'size-10 rounded-md' : 'w-full flex-1',
                      tileBgClass,
                    )}
                  >
                    <Icon className={cn(iconClass, list ? 'size-5' : 'size-10')} />
                  </span>
                  <span className={cn('min-w-0', list ? 'flex-1' : 'w-full px-3 py-2.5')}>
                    <span className="block truncate text-sm font-medium text-primary">
                      {filename}
                    </span>
                    <span className="mt-0.5 block truncate text-2xs text-muted">
                      {list ? `${extLabel} · ${date}` : extLabel}
                    </span>
                  </span>
                </>
              )}
            </button>
          );
        })}
      </div>
      <div
        className="my-4 flex flex-col items-center gap-3 text-center text-xs text-muted"
        role="status"
      >
        {pending
          ? '正在查找…'
          : failed
            ? '暂时无法读取资料'
            : !items.length
              ? next
                ? '这段记录中没有匹配的文件'
                : search
                  ? '没有找到相关资料'
                  : '这里还没有资料'
              : null}
        {next && !pending && (
          <Button onClick={loadMore}>
            {failed ? '重试' : search ? '继续搜索更早的消息' : '查看更早的资料'}
          </Button>
        )}
      </div>
      {selected && (
        <LibraryDetail
          {...props}
          item={selected}
          finalFocus={() => tiles.current.get(selected) ?? null}
          items={items}
          continuation={{ available: next !== null, pending, failed, loadMore }}
          thumbnail={thumbnail}
          select={select}
          dismiss={() => setSelected(undefined)}
        />
      )}
    </>
  );
}
