import { useCallback, useEffect, useState } from 'react';
import { resolveMediaUrl } from '@/design/attachmentPreview';

type OriginalMediaProps = {
  session: string;
  blobId: string;
  name: string;
  className: string;
  onUnavailable?: () => void;
} & ({ kind: 'image'; initialSrc?: never } | { kind: 'video'; initialSrc?: string | null });

// An <img> cannot distinguish codec errors from expired grants. Resolve a fresh
// grant before its first load, then fall back without downloading twice.
export function OriginalMedia({
  session,
  blobId,
  initialSrc,
  kind,
  name,
  className,
  onUnavailable,
}: OriginalMediaProps) {
  const [resolve, setResolve] = useState(!initialSrc);
  const [renewed, setRenewed] = useState<string>();
  const [failed, setFailed] = useState(false);

  const reportFailure = useCallback(() => {
    setFailed(true);
    onUnavailable?.();
  }, [onUnavailable]);

  useEffect(() => {
    if (!resolve) return;
    let current = true;
    void resolveMediaUrl(session, blobId, initialSrc).then((url) => {
      if (!current) return;
      if (url) setRenewed(url);
      else reportFailure();
    });
    return () => {
      current = false;
    };
  }, [session, blobId, initialSrc, resolve, reportFailure]);

  function handleError() {
    if (resolve) reportFailure();
    else setResolve(true);
  }

  const src = resolve ? renewed : initialSrc;
  if (failed || !src) {
    return (
      <span role="status" className="rounded-md bg-floating px-3 py-2 text-xs text-muted">
        {failed ? '暂时无法加载，可尝试下载' : '正在加载…'}
      </span>
    );
  }
  if (kind === 'image') {
    return <img src={src} alt={name} onError={handleError} className={className} />;
  }
  return (
    // biome-ignore lint/a11y/useMediaCaption: User-uploaded videos have no caption track.
    <video
      aria-label={name}
      src={src}
      controls
      preload="metadata"
      playsInline
      onError={handleError}
      className={className}
    />
  );
}
