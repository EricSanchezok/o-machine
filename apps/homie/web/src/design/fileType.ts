// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// File badges and reader modes are more specific than the history filters.
export type FileKind =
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

const EXTENSION_KINDS: Record<string, FileKind> = {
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

function extractExtension(base: string): string | null {
  const dot = base.lastIndexOf('.');
  if (dot <= 0 || dot >= base.length - 1) return null;
  const ext = base.slice(dot + 1).toLowerCase();
  return /^[a-z0-9]{1,8}$/.test(ext) ? ext : null;
}

// Some formats share a badge but use different readers (CSV/TSV), or
// transform the displayed text (JSON). Resolve their exact format first.
const FORMATS_BY_MIME = new Map([
  ['application/pdf', 'pdf'],
  ['text/csv', 'csv'],
  ['text/tab-separated-values', 'tsv'],
  ['text/markdown', 'md'],
  ['text/x-markdown', 'md'],
  ['application/msword', 'doc'],
  ['application/rtf', 'rtf'],
  ['application/vnd.openxmlformats-officedocument.wordprocessingml.document', 'docx'],
  ['application/vnd.openxmlformats-officedocument.spreadsheetml.sheet', 'xlsx'],
  ['application/vnd.openxmlformats-officedocument.presentationml.presentation', 'pptx'],
  ['application/vnd.ms-excel', 'xls'],
  ['application/vnd.ms-powerpoint', 'ppt'],
  ['application/vnd.apple.pages', 'pages'],
  ['application/vnd.apple.numbers', 'numbers'],
  ['application/vnd.apple.keynote', 'key'],
  ['application/vnd.oasis.opendocument.text', 'odt'],
  ['application/vnd.oasis.opendocument.spreadsheet', 'ods'],
  ['application/vnd.oasis.opendocument.presentation', 'odp'],
  ['application/zip', 'zip'],
  ['application/x-tar', 'tar'],
  ['application/gzip', 'gz'],
  ['application/x-7z-compressed', '7z'],
  ['application/vnd.rar', 'rar'],
  ['application/json', 'json'],
  ['application/toml', 'toml'],
  ['application/xml', 'xml'],
  ['text/html', 'html'],
  ['text/css', 'css'],
  ['text/javascript', 'js'],
  ['application/javascript', 'js'],
  ['text/x-rust', 'rs'],
  ['text/x-python', 'py'],
]);

function mediaFamily(type: string) {
  const slash = type.indexOf('/');
  if (slash < 1 || slash === type.length - 1 || type.slice(slash + 1) === '*') return null;
  const family = type.slice(0, slash);
  switch (family) {
    case 'image':
    case 'video':
    case 'audio':
    case 'text':
      return family;
    default:
      return null;
  }
}

// Only a compatible suffix can refine a recognized media family.
// Unknown files keep their filename hint. No label grants native file access.
export function resolveFileType(mime?: string | null, basename = '') {
  const type = mime?.split(';', 1)[0]?.trim().toLowerCase() ?? '';
  const family = mediaFamily(type);
  const extension = extractExtension(basename.trim());
  const hint = extension && (!family || EXTENSION_KINDS[extension] === family) ? extension : null;
  const format = FORMATS_BY_MIME.get(type) ?? hint;
  const kind = (format && EXTENSION_KINDS[format]) || family || 'generic';
  const readable = kind === 'markdown' || kind === 'csv' || kind === 'code' || kind === 'text';
  return { kind, format, readable };
}
