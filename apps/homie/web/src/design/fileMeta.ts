import type { ComponentType } from 'react';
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

export type FileCategory =
  | 'pdf'
  | 'doc'
  | 'sheet'
  | 'csv'
  | 'slides'
  | 'markdown'
  | 'text'
  | 'code'
  | 'image'
  | 'video'
  | 'audio'
  | 'archive'
  | 'generic';

export interface FileTypeMeta {
  category: FileCategory;
  /** Short uppercase file type label (e.g. `PDF`, `DOCX`, `CSV`, `RS`, `PNG`, `FILE`). */
  extLabel: string;
  /** Curated soft-solid Phosphor file glyph from `@/design/icons`. */
  Icon: ComponentType<{ className?: string }>;
  /** Semantic token icon color class (`tokens.css`). */
  iconClass: string;
  /** Semantic token soft tile background class (`tokens.css`). */
  tileBgClass: string;
}

interface CategoryStyle {
  fallbackLabel: string;
  Icon: ComponentType<{ className?: string }>;
  iconClass: string;
  tileBgClass: string;
}

const CATEGORY_STYLE: Record<FileCategory, CategoryStyle> = {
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

const EXT_TO_CATEGORY: Record<string, FileCategory> = {
  pdf: 'pdf',
  doc: 'doc',
  docx: 'doc',
  rtf: 'doc',
  pages: 'doc',
  odt: 'doc',
  xls: 'sheet',
  xlsx: 'sheet',
  numbers: 'sheet',
  ods: 'sheet',
  csv: 'csv',
  tsv: 'csv',
  ppt: 'slides',
  pptx: 'slides',
  key: 'slides',
  odp: 'slides',
  md: 'markdown',
  mdx: 'markdown',
  markdown: 'markdown',
  txt: 'text',
  log: 'text',
  ts: 'code',
  tsx: 'code',
  js: 'code',
  jsx: 'code',
  mjs: 'code',
  cjs: 'code',
  rs: 'code',
  py: 'code',
  go: 'code',
  java: 'code',
  kt: 'code',
  swift: 'code',
  c: 'code',
  cc: 'code',
  cpp: 'code',
  h: 'code',
  hpp: 'code',
  cs: 'code',
  rb: 'code',
  php: 'code',
  sh: 'code',
  bash: 'code',
  zsh: 'code',
  sql: 'code',
  json: 'code',
  yaml: 'code',
  yml: 'code',
  toml: 'code',
  xml: 'code',
  html: 'code',
  htm: 'code',
  css: 'code',
  scss: 'code',
  vue: 'code',
  svelte: 'code',
  ini: 'code',
  conf: 'code',
  png: 'image',
  jpg: 'image',
  jpeg: 'image',
  gif: 'image',
  webp: 'image',
  svg: 'image',
  heic: 'image',
  heif: 'image',
  bmp: 'image',
  ico: 'image',
  avif: 'image',
  mp4: 'video',
  mov: 'video',
  webm: 'video',
  mkv: 'video',
  avi: 'video',
  m4v: 'video',
  mp3: 'audio',
  wav: 'audio',
  m4a: 'audio',
  ogg: 'audio',
  flac: 'audio',
  aac: 'audio',
  opus: 'audio',
  zip: 'archive',
  tar: 'archive',
  gz: 'archive',
  tgz: 'archive',
  bz2: 'archive',
  xz: 'archive',
  '7z': 'archive',
  rar: 'archive',
};

function extractExtension(nameOrPath: string | null | undefined): string | null {
  if (!nameOrPath) return null;
  const base = fileBasename(nameOrPath).trim();
  const dot = base.lastIndexOf('.');
  if (dot <= 0 || dot >= base.length - 1) return null;
  const ext = base.slice(dot + 1).toLowerCase();
  return /^[a-z0-9]{1,8}$/.test(ext) ? ext : null;
}

function categoryFromMime(mime: string | null | undefined): FileCategory | null {
  if (!mime) return null;
  const normalized = mime.split(';')[0]?.trim().toLowerCase() ?? '';
  if (!normalized) return null;
  if (normalized === 'application/pdf') return 'pdf';
  if (normalized === 'text/csv' || normalized === 'text/tab-separated-values') return 'csv';
  if (normalized === 'text/markdown' || normalized === 'text/x-markdown') return 'markdown';
  if (normalized.startsWith('image/')) return 'image';
  if (normalized.startsWith('video/')) return 'video';
  if (normalized.startsWith('audio/')) return 'audio';
  if (
    normalized.includes('wordprocessingml') ||
    normalized === 'application/msword' ||
    normalized === 'application/rtf'
  ) {
    return 'doc';
  }
  if (normalized.includes('spreadsheetml') || normalized === 'application/vnd.ms-excel') {
    return 'sheet';
  }
  if (normalized.includes('presentationml') || normalized === 'application/vnd.ms-powerpoint') {
    return 'slides';
  }
  if (
    normalized === 'application/zip' ||
    normalized === 'application/x-tar' ||
    normalized === 'application/gzip' ||
    normalized === 'application/x-7z-compressed' ||
    normalized === 'application/vnd.rar'
  ) {
    return 'archive';
  }
  if (
    normalized === 'application/json' ||
    normalized === 'application/toml' ||
    normalized === 'application/xml' ||
    normalized === 'text/html' ||
    normalized === 'text/css' ||
    normalized === 'text/javascript' ||
    normalized === 'application/javascript' ||
    normalized === 'text/x-rust' ||
    normalized === 'text/x-python'
  ) {
    return 'code';
  }
  if (normalized.startsWith('text/')) return 'text';
  return null;
}

/**
 * Single source of truth resolving a filename/path and optional MIME type into its semantic
 * soft-solid Phosphor icon, uppercase type tag, and `tokens.css` color classes.
 */
export function resolveFileMeta(
  nameOrPath: string | null | undefined,
  mime?: string | null,
): FileTypeMeta {
  const ext = extractExtension(nameOrPath);
  const category = (ext ? EXT_TO_CATEGORY[ext] : undefined) ?? categoryFromMime(mime) ?? 'generic';
  const style = CATEGORY_STYLE[category];
  const extLabel = ext && ext.length <= 5 ? ext.toUpperCase() : style.fallbackLabel;

  return {
    category,
    extLabel,
    Icon: style.Icon,
    iconClass: style.iconClass,
    tileBgClass: style.tileBgClass,
  };
}
