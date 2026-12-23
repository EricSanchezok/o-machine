import { Dialog as BaseDialog } from '@base-ui/react/dialog';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { BlobReadTextOutput } from '@/bridge/generated';
import {
  type AttachmentPreviewTarget,
  triggerAttachmentDownload,
  triggerAttachmentNativeOpen,
  useAttachmentPreviewStore,
} from '@/design/attachmentPreview';
import { BlobPhoto } from '@/design/BlobPhoto';
import { useCopyFeedback } from '@/design/clipboard';
import { resolveFileMeta } from '@/design/fileMeta';
import { formatBytes } from '@/design/format';
import { CheckIcon, CloseIcon, CopyIcon, ExportIcon, ExternalLinkIcon } from '@/design/icons';
import { Markdown } from '@/design/Markdown';
import { OriginalMedia } from '@/design/OriginalMedia';
import { Button, Dialog, IconButton, SegmentedTabs, Skeleton } from '@/design/primitives';

type DocumentViewMode = 'rendered' | 'source';

const MAX_TABLE_PREVIEW_ROWS = 500;
const MAX_TABLE_PREVIEW_COLS = 64;
const MAX_TABLE_CELL_CHARS = 500;
const MAX_RICH_RENDER_BYTES = 256 * 1024;

interface ParsedTableHeader {
  key: string;
  label: string;
}

interface ParsedTableRow {
  key: string;
  cells: { key: string; value: string }[];
}

interface ParsedDelimitedTable {
  headers: ParsedTableHeader[];
  rows: ParsedTableRow[];
  clipped: boolean;
  colsClipped: boolean;
}

function appendBoundedCell(cell: string, ch: string): string {
  if (cell.length < MAX_TABLE_CELL_CHARS) {
    return cell + ch;
  }
  if (cell.length === MAX_TABLE_CELL_CHARS) {
    return `${cell}…`;
  }
  return cell;
}

/**
 * Bounded RFC-4180 CSV/TSV parser supporting quoted fields, escaped quotes, and multiline cells.
 * Stops scanning as soon as `MAX_TABLE_PREVIEW_ROWS + 1` data rows are parsed and caps column
 * count and per-cell display length so multi-megabyte files never stall the WebView main thread.
 */
function parseDelimitedTable(raw: string, delimiter: ',' | '\t'): ParsedDelimitedTable {
  const maxScannedRows = MAX_TABLE_PREVIEW_ROWS + 2; // 1 header + visible rows + 1 overflow sentinel
  const allRows: string[][] = [];
  let row: string[] = [];
  let cell = '';
  let inQuotes = false;
  let colsClipped = false;
  let stoppedEarly = false;

  const pushCell = () => {
    if (row.length < MAX_TABLE_PREVIEW_COLS) {
      row.push(cell);
    } else {
      colsClipped = true;
    }
    cell = '';
  };

  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (ch === undefined) break;
    if (inQuotes) {
      if (ch === '"') {
        if (raw[i + 1] === '"') {
          cell = appendBoundedCell(cell, '"');
          i += 1;
        } else {
          inQuotes = false;
        }
      } else {
        cell = appendBoundedCell(cell, ch);
      }
      continue;
    }

    if (ch === '"' && cell.length === 0) {
      inQuotes = true;
    } else if (ch === delimiter) {
      pushCell();
    } else if (ch === '\r' || ch === '\n') {
      if (ch === '\r' && raw[i + 1] === '\n') {
        i += 1;
      }
      pushCell();
      allRows.push(row);
      row = [];
      if (allRows.length >= maxScannedRows) {
        stoppedEarly = true;
        break;
      }
    } else {
      cell = appendBoundedCell(cell, ch);
    }
  }
  if (!stoppedEarly && (cell.length > 0 || row.length > 0)) {
    pushCell();
    allRows.push(row);
  }

  // Drop trailing blank lines when the full input was scanned.
  if (!stoppedEarly) {
    while (allRows.length > 0 && allRows.at(-1)?.every((c) => c.trim() === '')) {
      allRows.pop();
    }
  }

  const rawHeaders = allRows[0] ?? [];
  const headers: ParsedTableHeader[] = rawHeaders.map((label, colIdx) => ({
    key: `h-${colIdx}`,
    label: label || `列 ${colIdx + 1}`,
  }));
  const dataRows = allRows.slice(1);
  const clipped = stoppedEarly || dataRows.length > MAX_TABLE_PREVIEW_ROWS;
  const visibleRows = clipped ? dataRows.slice(0, MAX_TABLE_PREVIEW_ROWS) : dataRows;
  const rows: ParsedTableRow[] = visibleRows.map((cells, rowIdx) => ({
    key: `r-${rowIdx}`,
    cells: headers.map((header, colIdx) => ({
      key: `c-${rowIdx}-${header.key}`,
      value: cells[colIdx] ?? '',
    })),
  }));
  return {
    headers,
    rows,
    clipped,
    colsClipped,
  };
}

function isJsonAttachment(name: string, mime: string): boolean {
  const lowerName = name.toLowerCase();
  const baseMime = mime.split(';')[0]?.trim().toLowerCase() ?? '';
  return lowerName.endsWith('.json') || baseMime === 'application/json';
}

function isTsvAttachment(name: string, mime: string): boolean {
  const lowerName = name.toLowerCase();
  const baseMime = mime.split(';')[0]?.trim().toLowerCase() ?? '';
  return lowerName.endsWith('.tsv') || baseMime === 'text/tab-separated-values';
}

function countTextLines(text: string): number {
  if (!text) return 0;
  let lines = 1;
  for (let i = 0; i < text.length; i += 1) {
    if (text.charCodeAt(i) === 10) lines += 1;
  }
  return text.endsWith('\n') ? lines - 1 : lines;
}

function formatPrettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

function TextPreviewSheet({
  target,
  onClose,
}: {
  target: AttachmentPreviewTarget;
  onClose: () => void;
}) {
  const meta = resolveFileMeta(target.name, target.mime);
  const supportsModeToggle = meta.category === 'markdown' || meta.category === 'csv';
  const [viewMode, setViewMode] = useState<DocumentViewMode>('rendered');
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [data, setData] = useState<BlobReadTextOutput | null>(null);
  const [reloadTick, setReloadTick] = useState(0);
  const [downloading, setDownloading] = useState(false);
  const [openingNative, setOpeningNative] = useState(false);
  const { copied, copy } = useCopyFeedback();

  useEffect(() => {
    if (reloadTick < 0) return;
    let cancelled = false;
    setLoading(true);
    setError(null);
    setData(null);
    setViewMode('rendered');

    void homieBridge
      .readBlobText({ session: target.session, blobId: target.blobId, maxBytes: null })
      .then((res) => {
        if (!cancelled) {
          setData(res);
          setLoading(false);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(formatBridgeError(err));
          setLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [target.session, target.blobId, reloadTick]);

  const previewBytes = useMemo(
    () => (data ? new TextEncoder().encode(data.text).byteLength : 0),
    [data],
  );
  const tooLargeForRichRender = previewBytes > MAX_RICH_RENDER_BYTES;

  const formattedSource = useMemo(() => {
    if (!data) return '';
    if (!data.truncated && !tooLargeForRichRender && isJsonAttachment(target.name, target.mime)) {
      return formatPrettyJson(data.text);
    }
    return data.text;
  }, [data, target.mime, target.name, tooLargeForRichRender]);

  const parsedTable = useMemo(() => {
    if (!data || meta.category !== 'csv') return null;
    const delimiter = isTsvAttachment(target.name, target.mime) ? '\t' : ',';
    return parseDelimitedTable(data.text, delimiter);
  }, [data, meta.category, target.mime, target.name]);

  const subtitle = useMemo(() => {
    if (!data) return meta.extLabel;
    const parts = [meta.extLabel, formatBytes(data.totalBytes)];
    const lineCount = countTextLines(data.text);
    if (lineCount > 0) {
      parts.push(`${lineCount} 行`);
    }
    if (data.truncated) {
      parts.push(`仅预览前 ${formatBytes(previewBytes)}`);
    }
    return parts.join(' · ');
  }, [data, meta.extLabel, previewBytes]);

  const handleDownload = useCallback(async () => {
    if (downloading) return;
    setDownloading(true);
    await triggerAttachmentDownload({
      session: target.session,
      blobId: target.blobId,
      name: target.name,
      mime: target.mime,
    });
    setDownloading(false);
  }, [downloading, target.session, target.blobId, target.mime, target.name]);

  const handleOpenNative = useCallback(async () => {
    if (openingNative) return;
    setOpeningNative(true);
    await triggerAttachmentNativeOpen({
      session: target.session,
      blobId: target.blobId,
      name: target.name,
      mime: target.mime,
    });
    setOpeningNative(false);
  }, [openingNative, target.session, target.blobId, target.mime, target.name]);

  const modeOptions = useMemo(
    () =>
      meta.category === 'csv'
        ? ([
            { value: 'rendered', label: '表格' },
            { value: 'source', label: '源码' },
          ] as const)
        : ([
            { value: 'rendered', label: '预览' },
            { value: 'source', label: '源码' },
          ] as const),
    [meta.category],
  );

  const headerExtra = (
    <div className="flex flex-wrap items-center justify-between gap-2">
      <div>
        {supportsModeToggle ? (
          <SegmentedTabs value={viewMode} onValueChange={setViewMode} options={modeOptions} />
        ) : null}
      </div>
      <div className="flex items-center gap-1.5">
        {data ? (
          <Button
            size="sm"
            variant="ghost"
            onClick={() => void copy(formattedSource, '已复制全文')}
          >
            {copied ? (
              <CheckIcon className="h-3.5 w-3.5 text-ok" />
            ) : (
              <CopyIcon className="h-3.5 w-3.5" />
            )}
            <span>{copied ? '已复制' : '复制'}</span>
          </Button>
        ) : null}
        <Button
          size="sm"
          variant="ghost"
          disabled={openingNative}
          onClick={() => void handleOpenNative()}
        >
          <ExternalLinkIcon className="h-3.5 w-3.5" />
          <span>{openingNative ? '打开中…' : '系统打开'}</span>
        </Button>
        <Button
          size="sm"
          variant="soft"
          disabled={downloading}
          onClick={() => void handleDownload()}
        >
          <ExportIcon className="h-3.5 w-3.5" />
          <span>{downloading ? '下载中…' : '下载'}</span>
        </Button>
      </div>
    </div>
  );

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      variant="sheet"
      title={target.name}
      description={subtitle}
      headerExtra={headerExtra}
      className="w-[min(640px,calc(100%-24px))]"
    >
      {loading ? (
        <div className="space-y-3 py-1">
          <Skeleton className="h-5 w-2/5 rounded-sm" />
          <Skeleton className="h-4 w-full rounded-sm" />
          <Skeleton className="h-4 w-11/12 rounded-sm" />
          <Skeleton className="h-4 w-4/5 rounded-sm" />
          <Skeleton className="h-28 w-full rounded-md" />
        </div>
      ) : error ? (
        <div className="flex flex-col items-start gap-3 rounded-md bg-wash p-4">
          <p className="text-xs leading-relaxed text-secondary">{error}</p>
          <div className="flex items-center gap-2">
            <Button size="sm" variant="soft" onClick={() => setReloadTick((n) => n + 1)}>
              重试
            </Button>
            <Button size="sm" variant="ghost" onClick={() => void handleDownload()}>
              直接下载
            </Button>
          </div>
        </div>
      ) : data && meta.category === 'markdown' && viewMode === 'rendered' ? (
        tooLargeForRichRender ? (
          <div className="space-y-2.5">
            <p className="rounded-sm bg-wash px-3 py-2 text-2xs text-secondary">
              文件内容超过 {formatBytes(MAX_RICH_RENDER_BYTES)}
              ，已自动切换为纯文本源码预览以保持流畅；可点击右上角下载或系统打开查看完整渲染。
            </p>
            <pre className="homie-scroll m-0 overflow-x-auto rounded-md bg-wash/60 p-3.5 font-mono text-xs leading-relaxed whitespace-pre-wrap break-words text-primary">
              {formattedSource || '（空文件）'}
            </pre>
          </div>
        ) : (
          <Markdown>{data.text}</Markdown>
        )
      ) : data && meta.category === 'csv' && viewMode === 'rendered' && parsedTable ? (
        <div className="space-y-2.5">
          {parsedTable.headers.length === 0 ? (
            <p className="text-xs text-muted">空表格文件</p>
          ) : (
            <div className="homie-scroll overflow-x-auto rounded-md border border-hairline bg-wash/40">
              <table className="w-full border-collapse text-left text-xs">
                <thead className="bg-wash text-2xs font-medium text-secondary">
                  <tr>
                    {parsedTable.headers.map((header) => (
                      <th key={header.key} className="px-3 py-2 font-medium whitespace-nowrap">
                        {header.label}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody className="divide-y divide-hairline">
                  {parsedTable.rows.map((row) => (
                    <tr key={row.key}>
                      {row.cells.map((cell) => (
                        <td key={cell.key} className="px-3 py-2 align-top text-primary">
                          {cell.value}
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          {parsedTable.clipped || parsedTable.colsClipped ? (
            <p className="text-2xs text-muted">
              {[
                parsedTable.clipped ? `仅预览前 ${MAX_TABLE_PREVIEW_ROWS} 行` : null,
                parsedTable.colsClipped ? `仅预览前 ${MAX_TABLE_PREVIEW_COLS} 列` : null,
              ]
                .filter(Boolean)
                .join(' · ')}
              ，可点击右上角下载查看完整数据
            </p>
          ) : null}
        </div>
      ) : (
        <pre className="homie-scroll m-0 overflow-x-auto rounded-md bg-wash/60 p-3.5 font-mono text-xs leading-relaxed whitespace-pre-wrap break-words text-primary">
          {formattedSource || '（空文件）'}
        </pre>
      )}
    </Dialog>
  );
}

function ImageLightbox({
  target,
  onClose,
}: {
  target: AttachmentPreviewTarget;
  onClose: () => void;
}) {
  const [original, setOriginal] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [openingNative, setOpeningNative] = useState(false);

  const handleDownload = useCallback(async () => {
    if (downloading) return;
    setDownloading(true);
    await triggerAttachmentDownload({
      session: target.session,
      blobId: target.blobId,
      name: target.name,
      mime: target.mime,
    });
    setDownloading(false);
  }, [downloading, target.session, target.blobId, target.mime, target.name]);

  const handleOpenNative = useCallback(async () => {
    if (openingNative) return;
    setOpeningNative(true);
    await triggerAttachmentNativeOpen({
      session: target.session,
      blobId: target.blobId,
      name: target.name,
      mime: target.mime,
    });
    setOpeningNative(false);
  }, [openingNative, target.session, target.blobId, target.mime, target.name]);

  return (
    <BaseDialog.Root
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <BaseDialog.Portal>
        <BaseDialog.Backdrop className="fixed inset-0 z-60 bg-scrim backdrop-blur-sm transition-opacity duration-150 ease-out data-[ending-style]:opacity-0 data-[starting-style]:opacity-0" />
        <BaseDialog.Popup className="pointer-events-none fixed inset-4 z-70 flex flex-col items-center justify-center gap-3 outline-none transition-[transform,opacity] duration-150 ease-out data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
          <div className="homie-tactile pointer-events-auto flex max-w-full items-center gap-2 rounded-pill px-3 py-1.5 shadow-popover">
            <BaseDialog.Title className="max-w-64 truncate pl-1 text-xs font-medium text-primary">
              {target.name}
            </BaseDialog.Title>
            <div className="flex items-center gap-1">
              {!original && (
                <Button size="sm" variant="ghost" onClick={() => setOriginal(true)}>
                  原图
                </Button>
              )}
              <Button
                size="sm"
                variant="ghost"
                disabled={openingNative}
                onClick={() => void handleOpenNative()}
              >
                <ExternalLinkIcon className="h-3.5 w-3.5" />
                <span>{openingNative ? '打开中…' : '系统打开'}</span>
              </Button>
              <Button
                size="sm"
                variant="soft"
                disabled={downloading}
                onClick={() => void handleDownload()}
              >
                <ExportIcon className="h-3.5 w-3.5" />
                <span>{downloading ? '下载中…' : '下载'}</span>
              </Button>
              <IconButton label="关闭" onClick={onClose} className="h-7 w-7">
                <CloseIcon className="h-3.5 w-3.5" />
              </IconButton>
            </div>
          </div>

          <div className="pointer-events-auto relative flex min-h-0 w-full flex-1 items-center justify-center">
            {original ? (
              <OriginalMedia
                session={target.session}
                blobId={target.blobId}
                initialSrc={target.presignedUrl}
                name={target.name}
                kind="image"
                className="max-h-full max-w-full rounded-md object-contain shadow-popover"
              />
            ) : (
              <BlobPhoto
                session={target.session}
                blobId={target.blobId}
                name={target.name}
                thumbnail={target.thumbnail}
                size="viewer"
              />
            )}
          </div>
        </BaseDialog.Popup>
      </BaseDialog.Portal>
    </BaseDialog.Root>
  );
}

/**
 * Single global attachment preview host mounted lazily inside `PanelSurface`:
 * renders the in-app Markdown / CSV / JSON / Code Reader Sheet or elevated Image Lightbox.
 */
export default function AttachmentPreviewHost() {
  const active = useAttachmentPreviewStore((s) => s.active);
  const closePreview = useAttachmentPreviewStore((s) => s.closePreview);

  if (!active) return null;
  if (active.kind === 'image') {
    return <ImageLightbox key={active.blobId} target={active} onClose={closePreview} />;
  }
  return <TextPreviewSheet target={active} onClose={closePreview} />;
}
