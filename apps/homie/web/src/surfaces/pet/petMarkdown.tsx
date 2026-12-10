import type { ReactNode } from 'react';

interface ParsedBlock {
  offset: number;
  kind: 'paragraph' | 'heading' | 'ul' | 'ol' | 'quote' | 'code-chip';
  text: string;
  marker?: string;
}

/**
 * Strips dangling unclosed inline Markdown tokens (`**`, `*`, `` ` ``) at the tail of an active
 * live stream so raw punctuation never flashes while tokens are mid-flight.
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

const INLINE_TOKEN_RE = /`([^`\n]+)`|\*\*([^*\n]+)\*\*|\[([^\]\n]+)\]\([^)\n]+\)|\*([^*\n]+)\*/g;

function renderInline(text: string, streaming: boolean): ReactNode[] {
  const input = streaming ? sanitizeStreamingTail(text) : text;
  const nodes: ReactNode[] = [];
  let cursor = 0;

  for (const match of input.matchAll(INLINE_TOKEN_RE)) {
    const index = match.index ?? 0;
    if (index > cursor) {
      nodes.push(input.slice(cursor, index));
    }
    const [full, codeText, boldText, linkLabel, italicText] = match;
    if (codeText !== undefined) {
      nodes.push(
        <code
          key={`c-${index}`}
          className="rounded bg-accent-wash px-1 py-0.5 font-mono text-2xs text-accent"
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

function parseBlocks(source: string): ParsedBlock[] {
  const blocks: ParsedBlock[] = [];
  const lines = source.split('\n');
  let offset = 0;
  let inCodeFence = false;

  for (const rawLine of lines) {
    const lineOffset = offset;
    offset += rawLine.length + 1;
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
        <p key={`q-${block.offset}`} className="pl-2 text-secondary italic">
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
 * Lightweight, zero-dependency inline Markdown renderer crafted specifically for `PetBubble`.
 *
 * Keeps `PetSurface`'s bundle isolated from heavy `Streamdown` while turning AI Markdown
 * (**bold**, `code`, lists, headings, code fences) into crisp companion prose.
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
