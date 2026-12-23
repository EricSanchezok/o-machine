import type { ComponentType } from 'react';
import { type FileKind, resolveFileType } from '@/design/fileType';
import { fileBasename } from '@/design/format';
import {
  FileArchiveIcon,
  FileAudioIcon,
  FileCodeIcon,
  FileCsvIcon,
  FileDocIcon,
  FileIcon,
  FileImageIcon,
  FileMdIcon,
  FilePdfIcon,
  FilePptIcon,
  FileTxtIcon,
  FileVideoIcon,
  FileXlsIcon,
} from '@/design/icons';

export interface FileTypeMeta {
  kind: FileKind;
  readable: boolean;
  format: string | null;
  /** Short uppercase file type label (e.g. `PDF`, `DOCX`, `CSV`, `RS`, `PNG`, `FILE`). */
  extLabel: string;
  /** Curated soft-solid Phosphor file glyph from `@/design/icons`. */
  Icon: ComponentType<{ className?: string }>;
  /** Semantic token icon color class (`tokens.css`). */
  iconClass: string;
  /** Semantic token soft tile background class (`tokens.css`). */
  tileBgClass: string;
}

interface KindStyle {
  fallbackLabel: string;
  Icon: ComponentType<{ className?: string }>;
  iconClass: string;
  tileBgClass: string;
}

const KIND_STYLE: Record<FileKind, KindStyle> = {
  pdf: {
    fallbackLabel: 'PDF',
    Icon: FilePdfIcon,
    iconClass: 'text-err',
    tileBgClass: 'bg-err-wash',
  },
  doc: {
    fallbackLabel: 'DOC',
    Icon: FileDocIcon,
    iconClass: 'text-chart-4',
    tileBgClass: 'bg-chart-4/12',
  },
  sheet: {
    fallbackLabel: 'XLS',
    Icon: FileXlsIcon,
    iconClass: 'text-ok',
    tileBgClass: 'bg-ok-wash',
  },
  csv: {
    fallbackLabel: 'CSV',
    Icon: FileCsvIcon,
    iconClass: 'text-ok',
    tileBgClass: 'bg-ok-wash',
  },
  slides: {
    fallbackLabel: 'PPT',
    Icon: FilePptIcon,
    iconClass: 'text-warn',
    tileBgClass: 'bg-warn-wash',
  },
  markdown: {
    fallbackLabel: 'MD',
    Icon: FileMdIcon,
    iconClass: 'text-secondary',
    tileBgClass: 'bg-wash',
  },
  text: {
    fallbackLabel: 'TXT',
    Icon: FileTxtIcon,
    iconClass: 'text-secondary',
    tileBgClass: 'bg-wash',
  },
  code: {
    fallbackLabel: 'CODE',
    Icon: FileCodeIcon,
    iconClass: 'text-chart-4',
    tileBgClass: 'bg-chart-4/12',
  },
  image: {
    fallbackLabel: 'IMG',
    Icon: FileImageIcon,
    iconClass: 'text-accent',
    tileBgClass: 'bg-accent-wash',
  },
  video: {
    fallbackLabel: 'VIDEO',
    Icon: FileVideoIcon,
    iconClass: 'text-chart-5',
    tileBgClass: 'bg-chart-5/12',
  },
  audio: {
    fallbackLabel: 'AUDIO',
    Icon: FileAudioIcon,
    iconClass: 'text-chart-5',
    tileBgClass: 'bg-chart-5/12',
  },
  archive: {
    fallbackLabel: 'ZIP',
    Icon: FileArchiveIcon,
    iconClass: 'text-warn',
    tileBgClass: 'bg-warn-wash',
  },
  generic: {
    fallbackLabel: 'FILE',
    Icon: FileIcon,
    iconClass: 'text-muted',
    tileBgClass: 'bg-wash',
  },
};

/**
 * Single source of truth resolving a filename/path and optional MIME type into its semantic
 * soft-solid Phosphor icon, uppercase type tag, and `tokens.css` color classes.
 */
export function resolveFileMeta(
  nameOrPath: string | null | undefined,
  mime?: string | null,
): FileTypeMeta {
  const { kind, format, readable } = resolveFileType(mime, fileBasename(nameOrPath ?? ''));
  const style = KIND_STYLE[kind];
  return {
    kind,
    format,
    readable,
    extLabel: format && format.length <= 5 ? format.toUpperCase() : style.fallbackLabel,
    Icon: style.Icon,
    iconClass: style.iconClass,
    tileBgClass: style.tileBgClass,
  };
}
