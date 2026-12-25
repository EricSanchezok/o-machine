import { useEffect, useState } from 'react';
import { homieBridge } from '@/bridge/client';
import type { AttachmentQuery, ConversationAttachment } from '@/bridge/generated';

export type LibraryFilter = 'all' | ConversationAttachment['category'];
export const filters = [
  { value: 'all', label: '全部' },
  { value: 'photo', label: '照片' },
  { value: 'document', label: '文档' },
  { value: 'other', label: '其他' },
] as const;

type Cursor = Pick<AttachmentQuery, 'session' | 'beforeId'>;
const pagesPerBatch = 4;
const tilesPerBatch = 12;

// The caller keys the results by filter and query. Render each page as it
// arrives and resume from the first missing one if a later page fails.
export function useAttachmentSearch(session: string, filter: LibraryFilter, search: string) {
  const newest: Cursor = { session, beforeId: null };
  const [items, setItems] = useState<ConversationAttachment[]>([]);
  const [request, setRequest] = useState<Cursor | null>(newest);
  const [next, setNext] = useState<Cursor | null>(newest);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!request) return;
    let current = true;
    async function scan(cursor: Cursor) {
      let added = 0;
      for (let count = 0; count < pagesPerBatch; count++) {
        const page = await homieBridge.chatAttachments({
          ...cursor,
          category: filter === 'all' ? null : filter,
          search,
        });
        if (!current) return;
        if (page.items.length) {
          added += page.items.length;
          setItems((previous) => previous.concat(page.items));
        }
        const continuation = page.nextBeforeId
          ? { session: page.session, beforeId: page.nextBeforeId }
          : null;
        setNext(continuation);
        if (!continuation || added >= tilesPerBatch) break;
        cursor = continuation;
      }
      setRequest(null);
    }
    const timer = window.setTimeout(
      () => {
        void scan(request).catch(() => {
          if (current) {
            setFailed(true);
            setRequest(null);
          }
        });
      },
      search && !request.beforeId ? 180 : 0,
    );
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [filter, search, request]);

  function loadMore() {
    if (request || !next) return;
    setFailed(false);
    setRequest(next);
  }
  return { items, next, failed, pending: request !== null, loadMore };
}
