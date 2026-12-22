// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Lexer, type Token, type Tokens } from 'marked';

export const maxMarkdownDepth = 12;

export function listMarker(list: Tokens.List, index: number) {
  return list.ordered ? `${Number(list.start) + index}.` : '•';
}

export function parseMarkdown(text: string) {
  if (text.length > 65_536) return null;
  try {
    return Lexer.lex(text, { gfm: true, breaks: true });
  } catch {
    return null;
  }
}

// Tables and code need their own horizontal pan. Other block elements
// use the column width. A regular reply hugs its text.
export function markdownLayout(tokens: readonly Token[] | null) {
  if (!tokens) return 'compact';
  if (tokens.some((token) => token.type === 'table' || token.type === 'code')) return 'scrollable';
  if (tokens.some((token) => ['list', 'blockquote', 'hr'].includes(token.type))) return 'column';
  return 'compact';
}

// Preserve code literals and link labels. A quote never needs the destination
// of an inline link or the URL of an image.
function visibleText(tokens: Token[], depth = 0): string {
  return tokens
    .map((token) => {
      if (depth >= maxMarkdownDepth) return token.raw;
      if (token.type === 'space' || token.type === 'br' || token.type === 'hr') return ' ';
      if (token.type === 'list') {
        const list = token as Tokens.List;
        return list.items
          .map((item, index) => `${listMarker(list, index)} ${visibleText(item.tokens, depth + 1)}`)
          .join(' ');
      }
      const body =
        'tokens' in token && token.tokens
          ? visibleText(token.tokens, depth + 1)
          : 'text' in token
            ? token.text
            : token.raw;
      if (token.type === 'heading' || token.type === 'paragraph' || token.type === 'code') {
        return `${body} `;
      }
      return body;
    })
    .join('');
}

export function markdownPreview(text: string) {
  // Bound work even for a large thread with repeated references. Leave room
  // for syntax beyond the visible excerpt, e.g. an inline URL.
  const prefix = text.slice(0, 2048);
  const tokens = parseMarkdown(prefix);
  return tokens ? visibleText(tokens).replace(/\s+/gu, ' ').trim() : prefix;
}
