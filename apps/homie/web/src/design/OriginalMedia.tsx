import { useCallback, useEffect, useState } from 'react';
import { refreshPresignedBlobUrl } from '@/design/attachmentPreview';

interface OriginalMediaProps {
  session: string;
  blobId: string;
  initialSrc?: string | null;
  kind: 'image' | 'video';
  name: string;
  className: string;
  onUnavailable?: () => void;
}

/** Only videos and explicit original opens need a full-file URL. Renew once per source. */
export function OriginalMedia({
  session,
  blobId,
  initialSrc,
  kind,
  name,
  className,
  onUnavailable,
}: OriginalMediaProps) {
  const [refresh, setRefresh] = useState(!initialSrc);
  const [renewed, setRenewed] = useState<string>();
  const [failed, setFailed] = useState(false);

  const reportFailure = useCallback(() => {
    setFailed(true);
    onUnavailable?.();
  }, [onUnavailable]);

  useEffect(() => {
    if (!refresh) return;
    let current = true;
    void refreshPresignedBlobUrl(session, blobId, initialSrc).then((url) => {
      if (!current) return;
      if (url) setRenewed(url);
      else reportFailure();
    });
    return () => {
      current = false;
    };
  }, [session, blobId, initialSrc, refresh, reportFailure]);

  function handleError() {
    if (refresh) reportFailure();
    else setRefresh(true);
  }

  const src = refresh ? renewed : initialSrc;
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
