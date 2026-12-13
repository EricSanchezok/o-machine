import type { ReactNode } from 'react';

type ParsedTableCell = { key: string; text: string };
type ParsedTableRow = { key: string; cells: ParsedTableCell[] };

type ParsedBlock =
  | { offset: number; kind: 'paragraph' | 'heading' | 'ul' | 'quote' | 'code-chip'; text: string }
  | { offset: number; kind: 'ol'; marker: string; text: string }
  | { offset: number; kind: 'hr' }
  | { offset: number; kind: 'table'; headers: ParsedTableCell[]; rows: ParsedTableRow[] };

/**
 * Strips dangling unclosed inline Markdown tokens (`**`, `` ` ``) at the tail of an active live
 * stream so raw punctuation never flashes mid-flight.
 */
function sanitizeStreamingTail(raw: string): string {
  let out = raw;
  const boldCount = (out.match(/\*\*/g) ?? []).length;
  if (boldCount % 2 === 1) {
    const idx = out.lastIndexOf('**');
    if (idx >= 0) out = out.slice(0, idx) + out.slice(idx + 2);
  }
  const tickCount = (out.match(/`/g) ?? []).length;
  if (tickCount % 2 === 1) {
    const idx = out.lastIndexOf('`');
    if (idx >= 0) out = out.slice(0, idx) + out.slice(idx + 1);
  }
  return out;
}

const INLINE_TOKEN_RE =
  /`([^`\n]+)`|\*\*([^*\n]+)\*\*|~~([^~\n]+)~~|\[([^\]\n]+)\]\([^)\n]+\)|\*([^*\n]+)\*/g;

function renderInline(text: string, streaming: boolean): ReactNode[] {
  const input = streaming ? sanitizeStreamingTail(text) : text;
  const nodes: ReactNode[] = [];
  let cursor = 0;

  for (const match of input.matchAll(INLINE_TOKEN_RE)) {
    const index = match.index ?? 0;
    if (index > cursor) {
      nodes.push(input.slice(cursor, index));
    }
    const [full, codeText, boldText, strikeText, linkLabel, italicText] = match;
    if (codeText !== undefined) {
      nodes.push(
        <code
          key={`c-${index}`}
          className="rounded bg-wash px-1 py-0.5 font-mono text-2xs text-primary"
        >
          {codeText}
        </code>,
      );
    } else if (boldText !== undefined) {
      nodes.push(
        <strong key={`b-${index}`} className="font-semibold text-primary">
          {boldText}
        </strong>,
      );
    } else if (strikeText !== undefined) {
      nodes.push(
        <del key={`s-${index}`} className="text-muted line-through">
          {strikeText}
        </del>,
      );
    } else if (linkLabel !== undefined) {
      nodes.push(
        <span
          key={`l-${index}`}
          className="font-medium text-accent underline decoration-accent/40 underline-offset-2"
        >
          {linkLabel}
        </span>,
      );
    } else if (italicText !== undefined) {
      nodes.push(
        <em key={`i-${index}`} className="italic">
          {italicText}
        </em>,
      );
    }
    cursor = index + full.length;
  }

  if (cursor < input.length) {
    nodes.push(input.slice(cursor));
  }
  return nodes;
}

const TABLE_SEP_CELL_RE = /^:?-{2,}:?$/;
const HR_RE = /^(?:-{3,}|\*{3,}|_{3,})$/;

function splitTableRow(line: string): string[] | null {
  const trimmed = line.trim();
  if (!trimmed.includes('|')) return null;
  let core = trimmed;
  if (core.startsWith('|')) core = core.slice(1);
  if (core.endsWith('|')) core = core.slice(0, -1);
  const cells = core.split('|').map((cell) => cell.trim());
  return cells.length >= 2 ? cells : null;
}

function isTableSeparator(line: string, expectedCols: number): boolean {
  const cells = splitTableRow(line);
  if (!cells || cells.length !== expectedCols) return false;
  return cells.every((cell) => TABLE_SEP_CELL_RE.test(cell));
}

function parseBlocks(source: string): ParsedBlock[] {
  const blocks: ParsedBlock[] = [];
  const lines = source.split('\n');
  const offsets: number[] = [];
  let cursor = 0;
  for (const line of lines) {
    offsets.push(cursor);
    cursor += line.length + 1;
  }

  let inCodeFence = false;
  for (let i = 0; i < lines.length; i++) {
    const rawLine = lines[i] ?? '';
    const lineOffset = offsets[i] ?? 0;
    const trimmed = rawLine.trim();

    if (trimmed.startsWith('```')) {
      if (!inCodeFence) {
        inCodeFence = true;
        const lang = trimmed.slice(3).trim();
        blocks.push({
          offset: lineOffset,
          kind: 'code-chip',
          text: lang ? `${lang} 代码块 · 主面板查看` : '代码块 · 主面板查看',
        });
      } else {
        inCodeFence = false;
      }
      continue;
    }
    if (inCodeFence || trimmed.length === 0) {
      continue;
    }

    // GFM pipe table (`| h1 | h2 |` + `|---|---|` + rows)
    const headerCells = splitTableRow(trimmed);
    const nextLine = lines[i + 1];
    if (headerCells && nextLine !== undefined && isTableSeparator(nextLine, headerCells.length)) {
      const headers: ParsedTableCell[] = headerCells.map((text, col) => ({
        key: `th-${lineOffset}-c${col}`,
        text,
      }));
      const rows: ParsedTableRow[] = [];
      let j = i + 2;
      while (j < lines.length) {
        const candidate = (lines[j] ?? '').trim();
        if (candidate.length === 0) break;
        const cells = splitTableRow(candidate);
        if (!cells) break;
        const rowOffset = offsets[j] ?? lineOffset + j;
        const normalized: ParsedTableCell[] = headerCells.map((_, col) => ({
          key: `td-${rowOffset}-c${col}`,
          text: cells[col] ?? '',
        }));
        rows.push({ key: `tr-${rowOffset}`, cells: normalized });
        j += 1;
      }
      blocks.push({ offset: lineOffset, kind: 'table', headers, rows });
      i = j - 1;
      continue;
    }

    if (HR_RE.test(trimmed)) {
      blocks.push({ offset: lineOffset, kind: 'hr' });
      continue;
    }

    const headingMatch = trimmed.match(/^#{1,6}\s+(.+)$/);
    if (headingMatch?.[1]) {
      blocks.push({ offset: lineOffset, kind: 'heading', text: headingMatch[1] });
      continue;
    }

    const olMatch = trimmed.match(/^(\d+[.)])\s+(.+)$/);
    if (olMatch?.[1] && olMatch[2]) {
      blocks.push({
        offset: lineOffset,
        kind: 'ol',
        marker: olMatch[1],
        text: olMatch[2],
      });
      continue;
    }

    const ulMatch = trimmed.match(/^[-*•]\s+(.+)$/);
    if (ulMatch?.[1]) {
      blocks.push({ offset: lineOffset, kind: 'ul', text: ulMatch[1] });
      continue;
    }

    const quoteMatch = trimmed.match(/^>\s?(.*)$/);
    if (quoteMatch?.[1] !== undefined) {
      blocks.push({ offset: lineOffset, kind: 'quote', text: quoteMatch[1] });
      continue;
    }

    blocks.push({ offset: lineOffset, kind: 'paragraph', text: trimmed });
  }

  return blocks;
}

function StreamCursorDot() {
  return (
    <span
      aria-hidden="true"
      className="ml-1 inline-block h-1.5 w-1.5 rounded-pill bg-accent align-middle opacity-85"
    />
  );
}

function renderBlock(block: ParsedBlock, streaming: boolean, isLast: boolean): ReactNode {
  const showDot = streaming && isLast;

  switch (block.kind) {
    case 'heading':
      return (
        <p key={`h-${block.offset}`} className="font-semibold text-primary">
          {renderInline(block.text, streaming)}
          {showDot ? <StreamCursorDot /> : null}
        </p>
      );
    case 'hr':
      return <hr key={`hr-${block.offset}`} className="my-1.5 border-0 border-t border-hairline" />;
    case 'table':
      return (
        <div
          key={`tbl-${block.offset}`}
          className="homie-scroll my-1 overflow-x-auto rounded-sm border border-hairline"
        >
          <table className="w-full border-collapse text-left text-2xs">
            <thead>
              <tr className="bg-wash text-secondary">
                {block.headers.map((header) => (
                  <th key={header.key} className="px-2 py-1 font-medium whitespace-nowrap">
                    {renderInline(header.text, streaming)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {block.rows.map((row) => (
                <tr key={row.key} className="border-t border-hairline">
                  {row.cells.map((cell, colIdx) => (
                    <td
                      key={cell.key}
                      className={
                        colIdx === 0
                          ? 'px-2 py-1 text-secondary whitespace-nowrap'
                          : 'px-2 py-1 text-primary'
                      }
                    >
                      {renderInline(cell.text, streaming)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
    case 'ol':
      return (
        <div key={`ol-${block.offset}`} className="flex items-start gap-1.5">
          <span className="shrink-0 font-semibold text-accent">{block.marker}</span>
          <p className="min-w-0 flex-1">
            {renderInline(block.text, streaming)}
            {showDot ? <StreamCursorDot /> : null}
          </p>
        </div>
      );
    case 'ul':
      return (
        <div key={`ul-${block.offset}`} className="flex items-start gap-1.5">
          <span
            aria-hidden="true"
            className="mt-[7px] h-1 w-1 shrink-0 rounded-pill bg-accent opacity-80"
          />
          <p className="min-w-0 flex-1">
            {renderInline(block.text, streaming)}
            {showDot ? <StreamCursorDot /> : null}
          </p>
        </div>
      );
    case 'quote':
      return (
        <p
          key={`q-${block.offset}`}
          className="border-l-2 border-hairline pl-2 text-secondary italic"
        >
          {renderInline(block.text, streaming)}
          {showDot ? <StreamCursorDot /> : null}
        </p>
      );
    case 'code-chip':
      return (
        <span
          key={`code-${block.offset}`}
          className="inline-flex items-center rounded-sm bg-wash px-2 py-0.5 font-mono text-2xs text-secondary"
        >
          {block.text}
        </span>
      );
    case 'paragraph':
      return (
        <p key={`p-${block.offset}`}>
          {renderInline(block.text, streaming)}
          {showDot ? <StreamCursorDot /> : null}
        </p>
      );
  }
}

/**
 * Extracts a clean one-line plain preview title for peeking back cards inside `PetBubble`'s stack.
 */
export function extractBubbleHeadline(source: string): string {
  for (const rawLine of source.split('\n')) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('```') || HR_RE.test(trimmed)) continue;
    const cleaned = trimmed
      .replace(/^#{1,6}\s+/, '')
      .replace(/^[-*•>\d.)]+\s+/, '')
      .replace(/\*\*|~~|`/g, '')
      .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
      .trim();
    if (cleaned.length > 0) return cleaned;
  }
  return source.trim();
}

/**
 * Lightweight, zero-dependency Markdown renderer crafted specifically for `PetBubble`.
 *
 * Keeps `PetSurface`'s bundle isolated from heavy `Streamdown` while turning AI Markdown
 * (**bold**, `code`, GFM tables, lists, headings, rules, code fences) into crisp companion prose.
 */
export function PetMarkdown({ text, streaming }: { text: string; streaming: boolean }) {
  const blocks = parseBlocks(text);
  if (blocks.length === 0) return null;

  return (
    <div className="space-y-1.5 break-words">
      {blocks.map((block, idx) => renderBlock(block, streaming, idx === blocks.length - 1))}
    </div>
  );
}
