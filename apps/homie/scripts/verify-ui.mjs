#!/usr/bin/env node
// verify-ui.mjs — Deterministic anti-drift design-system & boundary gate for apps/homie/web.
// Zero dependencies; Node >= 18. Exits non-zero on any violation.
//
// Enforces:
// 1. Single SPA entry: exactly one HTML file (`index.html`) exists under `apps/homie/web/`.
// 2. Semantic color discipline: hardcoded color literals (`#hex`, `rgb/rgba/hsl/hsla(...)`) are
//    forbidden everywhere in `src/` except `src/design/tokens.css` and `src/avatar/**`.
// 3. No raw Tailwind palette utilities (`bg-gray-*`, `text-slate-*`, etc.) or arbitrary font
//    escape hatches (`text-[...]`, `font-[...]`) outside `src/avatar/**`.
// 4. Strict IPC boundary: `@tauri-apps/*` imports are forbidden outside `src/bridge/**` and
//    `src/main.tsx`.
// 5. No inline style color/typography overrides (`style={{ color / background / fontFamily /
//    fontSize }}`) outside `src/design/**` and `src/avatar/**`.
// 6. Single icon library discipline: only `@phosphor-icons/react` (re-exported via
//    `src/design/icons.tsx`) is permitted; mixed icon libraries (`lucide-react`, etc.) are forbidden.
// 7. Zero click/focus highlight borders: `focus*:ring-*`, `focus*:border-*`, `focus-visible:outline-*`,
//    and `ring-accent` are forbidden across `src/` so clicks never draw colored rings or boxes.
import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SKIP_DIRS = new Set(['node_modules', 'dist', '.vite', 'target', '.git']);
const CODE_EXT_RE = /\.(?:ts|tsx|css)$/;

const HARDCODED_COLOR_RE =
  /(?:#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})\b|\b(?:rgb|rgba|hsl|hsla)\s*\()/g;

const RAW_TAILWIND_PALETTE_RE =
  /\b(?:bg|text|border|ring|outline|fill|stroke|from|via|to|divide|placeholder|decoration|accent|caret)-(?:slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)-(?:50|100|200|300|400|500|600|700|800|900|950)\b/g;

const ARBITRARY_TYPOGRAPHY_RE =
  /\b(?:text-\[\s*\d+(?:\.\d+)?(?:px|rem|em|pt)\s*\]|font-\[[^\]]+\])/g;

const TAURI_IMPORT_RE =
  /(?:from\s+['"]@tauri-apps\/[^'"]+['"]|import\s*\(\s*['"]@tauri-apps\/[^'"]+['"]\s*\))/g;

const INLINE_STYLE_DRIFT_RE =
  /\bstyle\s*=\s*\{\{[^}]*\b(?:color|background|backgroundColor|fontFamily|fontSize)\s*:/g;

const FORBIDDEN_ICON_LIB_RE =
  /from\s+['"](?:lucide-react|react-icons(?:\/[^'"]*)?|@heroicons\/[^'"]+|@tabler\/icons-react)['"]/g;

const FORBIDDEN_FOCUS_RING_RE =
  /\b(?:(?:focus|focus-visible|focus-within):(?:ring(?:-[^\s'"]+)?|border(?:-[^\s'"]+)?|outline-(?!none\b)[^\s'"]+)|ring-accent)\b/g;

async function collectFiles(dir, predicate, out = []) {
  let entries;
  try {
    entries = await readdir(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  entries.sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    if (SKIP_DIRS.has(entry.name)) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      await collectFiles(full, predicate, out);
    } else if (entry.isFile() && predicate(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

function stripComments(source, isCss) {
  let cleaned = source.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '));
  if (!isCss) {
    cleaned = cleaned.replace(/(^|[^:])\/\/.*$/gm, '$1');
  }
  return cleaned;
}

function lineNumberAt(text, index) {
  let line = 1;
  for (let i = 0; i < index; i += 1) {
    if (text.charCodeAt(i) === 10) line += 1;
  }
  return line;
}

export async function verifyHomieUi(homieRoot) {
  const webRoot = path.join(homieRoot, 'web');
  const srcRoot = path.join(webRoot, 'src');
  const errors = [];

  const htmlFiles = await collectFiles(webRoot, (name) => name.endsWith('.html'));
  const relHtmlFiles = htmlFiles.map((f) => path.relative(webRoot, f).split(path.sep).join('/'));
  if (relHtmlFiles.length !== 1 || relHtmlFiles[0] !== 'index.html') {
    errors.push(
      `web/: expected strictly one SPA entry 'index.html', found [${relHtmlFiles.join(', ')}]`,
    );
  }

  const srcFiles = await collectFiles(srcRoot, (name) => CODE_EXT_RE.test(name));
  for (const absPath of srcFiles) {
    const rel = path.relative(webRoot, absPath).split(path.sep).join('/');
    const raw = (await readFile(absPath, 'utf8')).replace(/\r\n/g, '\n');
    const isCss = rel.endsWith('.css');
    const text = stripComments(raw, isCss);

    const isTokensCss = rel === 'src/design/tokens.css';
    const isAvatarSandbox = rel.startsWith('src/avatar/');
    const isDesignLayer = rel.startsWith('src/design/');
    const isBridgeLayer = rel.startsWith('src/bridge/') || rel === 'src/main.tsx';

    if (!isTokensCss && !isAvatarSandbox) {
      for (const m of text.matchAll(HARDCODED_COLOR_RE)) {
        errors.push(
          `${rel}:${lineNumberAt(text, m.index)}: hardcoded color '${m[0]}' forbidden outside src/design/tokens.css and src/avatar/ (use semantic design tokens)`,
        );
      }
    }

    if (!isAvatarSandbox) {
      for (const m of text.matchAll(RAW_TAILWIND_PALETTE_RE)) {
        errors.push(
          `${rel}:${lineNumberAt(text, m.index)}: raw Tailwind palette class '${m[0]}' forbidden (use semantic token utilities from src/design/tokens.css)`,
        );
      }
      for (const m of text.matchAll(ARBITRARY_TYPOGRAPHY_RE)) {
        errors.push(
          `${rel}:${lineNumberAt(text, m.index)}: arbitrary typography override '${m[0]}' forbidden (use tokenized text scale and font families)`,
        );
      }
    }

    if (!isBridgeLayer) {
      for (const m of text.matchAll(TAURI_IMPORT_RE)) {
        errors.push(
          `${rel}:${lineNumberAt(text, m.index)}: direct @tauri-apps/* import forbidden outside src/bridge/ and src/main.tsx`,
        );
      }
    }

    if (!isDesignLayer && !isAvatarSandbox && !isCss) {
      for (const m of text.matchAll(INLINE_STYLE_DRIFT_RE)) {
        errors.push(
          `${rel}:${lineNumberAt(text, m.index)}: inline style color/typography override forbidden outside src/design/ and src/avatar/`,
        );
      }
    }

    if (!isCss) {
      for (const m of text.matchAll(FORBIDDEN_ICON_LIB_RE)) {
        errors.push(
          `${rel}:${lineNumberAt(text, m.index)}: mixed icon library import forbidden (use curated soft-solid icons from '@/design/icons')`,
        );
      }
      for (const m of text.matchAll(FORBIDDEN_FOCUS_RING_RE)) {
        errors.push(
          `${rel}:${lineNumberAt(text, m.index)}: click/focus border or ring utility '${m[0]}' forbidden (Homie locks zero focus-ring outlines)`,
        );
      }
    }
  }

  return { errors, count: srcFiles.length };
}

async function main() {
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const defaultHomieRoot = path.resolve(scriptDir, '..');
  const homieRoot = path.resolve(process.argv[2] ?? defaultHomieRoot);
  const { errors, count } = await verifyHomieUi(homieRoot);
  if (errors.length > 0) {
    for (const err of errors) console.error(`verify-ui: ${err}`);
    process.exit(1);
  }
  console.log(`verify-ui: OK (${count} source files, 1 SPA entry)`);
}

const isMain =
  process.argv[1] &&
  pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url;
if (isMain) {
  main().catch((err) => {
    console.error(`verify-ui: fatal ${err.message}`);
    process.exit(2);
  });
}
