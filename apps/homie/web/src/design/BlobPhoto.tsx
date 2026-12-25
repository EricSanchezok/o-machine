import { useEffect, useRef, useState } from 'react';
import { homieBridge } from '@/bridge/client';
import type { BlobPreviewInput } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { FileImageIcon } from '@/design/icons';
import { Button } from '@/design/primitives/Button';

interface BlobPhotoProps extends BlobPreviewInput {
  name: string;
  compact?: boolean;
  thumbnail?: string;
}

/** Key each occurrence by session, blob and size. Never fetch an original to fill a tile. */
export function BlobPhoto({ session, blobId, size, name, thumbnail, compact }: BlobPhotoProps) {
  const box = useRef<HTMLSpanElement>(null);
  const [url, setUrl] = useState<string>();
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [placeholderFailed, setPlaceholderFailed] = useState(false);
  const viewer = size === 'viewer';

  useEffect(() => {
    const node = box.current;
    if (!node) return;
    let timer: number | undefined;
    let current = true;
    let requested = false;
    let visible = viewer;
    function schedule() {
      window.clearTimeout(timer);
      if (requested || !visible || document.hidden) return;
      timer = window.setTimeout(
        () => {
          requested = true;
          void homieBridge.blobPreview({ session, blobId, size }).then(
            (src) => {
              if (current) setUrl(src);
            },
            () => {
              if (current) setFailed(true);
            },
          );
        },
        viewer || attempt > 0 ? 0 : 180,
      );
    }
    const observer = new IntersectionObserver((entries) => {
      visible = entries.some((entry) => entry.isIntersecting);
      schedule();
    });
    if (!viewer) observer.observe(node);
    document.addEventListener('visibilitychange', schedule);
    schedule();
    return () => {
      current = false;
      observer.disconnect();
      document.removeEventListener('visibilitychange', schedule);
      window.clearTimeout(timer);
    };
  }, [session, blobId, size, viewer, attempt]);

  function retry() {
    setFailed(false);
    setLoaded(false);
    setUrl(undefined);
    setAttempt((previous) => previous + 1);
  }

  return (
    <span
      ref={box}
      className="absolute inset-0 flex flex-col items-center justify-center gap-2 overflow-hidden text-muted"
    >
      {!loaded &&
        (thumbnail && !placeholderFailed ? (
          <img
            alt=""
            src={thumbnail}
            onError={() => setPlaceholderFailed(true)}
            className="absolute inset-0 h-full w-full object-contain"
          />
        ) : (
          <>
            <FileImageIcon className={compact ? 'size-4' : 'size-7'} />
            {failed && !compact && (
              <span className="block w-full truncate px-3 text-center text-xs">{name}</span>
            )}
          </>
        ))}
      {url && !failed && (
        <img
          alt={name}
          decoding="async"
          onLoad={() => setLoaded(true)}
          fetchPriority={viewer ? 'high' : 'low'}
          src={url}
          onError={() => setFailed(true)}
          className={cn(
            'absolute inset-0 h-full w-full',
            !loaded && 'opacity-0',
            viewer ? 'object-contain' : 'object-cover',
          )}
        />
      )}
      {failed && viewer && (
        <span
          role="status"
          className="absolute bottom-2 flex max-w-full items-center gap-2 rounded-pill bg-floating px-3 py-1 text-xs text-secondary shadow-float"
        >
          暂时无法预览，可打开原图
          <Button size="sm" variant="ghost" onClick={retry}>
            重试
          </Button>
        </span>
      )}
    </span>
  );
}
