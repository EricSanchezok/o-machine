import { useEffect, useRef, useState } from 'react';
import { homieBridge } from '@/bridge/client';
import type { AttachmentReference, PreviewSize } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { FileImageIcon } from '@/design/icons';

interface PhotoProps {
  reference: AttachmentReference;
  size: PreviewSize;
  thumbnail?: string;
}

// Each image belongs to a single mounted occurrence. A fast scroll must not
// start a series of downloads. A viewer request never replaces a usable tile.
export function LibraryPhoto({ reference, size, thumbnail }: PhotoProps) {
  const box = useRef<HTMLDivElement>(null);
  const [url, setUrl] = useState<string>();
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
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
          void homieBridge
            .blobPreview({
              session: reference.session,
              blobId: reference.blobId,
              size,
            })
            .then(
              (src) => {
                if (current) setUrl(src);
              },
              () => {
                if (current) setFailed(true);
              },
            );
        },
        viewer ? 0 : 180,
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
  }, [reference, size, viewer]);

  return (
    <div
      ref={box}
      className="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-wash text-muted"
    >
      {!loaded &&
        (thumbnail ? (
          <img alt="" src={thumbnail} className="absolute inset-0 h-full w-full object-contain" />
        ) : (
          <>
            <FileImageIcon className="size-7" />
            {failed && viewer && <p className="text-xs">暂时无法预览，可尝试打开原图</p>}
          </>
        ))}
      {url && !failed && (
        <img
          alt=""
          decoding="async"
          onLoad={() => setLoaded(true)}
          fetchPriority={viewer ? 'high' : 'low'}
          src={url}
          onError={() => setFailed(true)}
          className={cn(
            'absolute inset-0 h-full w-full',
            viewer ? 'object-contain' : 'object-cover',
          )}
        />
      )}
    </div>
  );
}
