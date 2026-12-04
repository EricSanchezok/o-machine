#!/usr/bin/env node
// verify-rust-hygiene.mjs — Rust source & test hygiene gate.
// Enforces three deterministic workspace invariants across `crates/`, `extensions/`, and `apps/`:
// 1. Every `.rs` file must begin with the standard MPL-2.0 file header.
// 2. Production `{crates,extensions,apps}/*/src/**/*.rs` files must never contain inline `#[cfg(test)]`,
//    `#[test]`, or `#[tokio::test]` blocks (because `[lib] test = false` would silently
//    leave dead uncompiled test code inside `src/`).
// 3. Direct `std::env::var*` reads in production `src/` files are restricted strictly to each
//    executable's single authoritative `{apps,extensions}/*/src/env.rs` registry (plus `crates/oracle`'s
//    explicit opt-in `discover_providers_from_process_env` helper in `crates/oracle/src/catalog.rs`).
import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';

const MPL_HEADER_PREFIX =
  '// This Source Code Form is subject to the terms of the Mozilla Public\n' +
  '// License, v. 2.0. If a copy of the MPL was not distributed with this\n' +
  '// file, You can obtain one at https://mozilla.org/MPL/2.0/.';

const INLINE_TEST_ATTR_RE = /#\s*\[\s*(?:cfg\s*\(\s*test\s*\)|(?:tokio::)?test\b)/;
const DIRECT_STD_ENV_RE = /\bstd::env::var(?:_os|s|s_os)?\b/;
const ALLOWED_STD_ENV_SRC_RE =
  /^(?:(?:apps|extensions)\/[^/]+\/src\/env\.rs|crates\/oracle\/src\/catalog\.rs)$/;

async function collectRustFiles(dir, out = []) {
  let entries;
  try {
    entries = await readdir(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  entries.sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    if (entry.name === 'target' || entry.name.startsWith('.')) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      await collectRustFiles(full, out);
    } else if (entry.isFile() && entry.name.endsWith('.rs')) {
      out.push(full);
    }
  }
  return out;
}

export async function verifyRustHygiene(repoRoot) {
  const rustFiles = [];
  for (const rootName of ['crates', 'extensions', 'apps']) {
    await collectRustFiles(path.join(repoRoot, rootName), rustFiles);
  }
  const errors = [];

  for (const absPath of rustFiles) {
    const rel = path.relative(repoRoot, absPath).split(path.sep).join('/');
    const raw = await readFile(absPath, 'utf8');
    const normalized = raw.replace(/\r\n/g, '\n');

    if (!normalized.startsWith(MPL_HEADER_PREFIX)) {
      errors.push(`${rel}: missing canonical MPL-2.0 license header`);
    }

    if (/^(?:crates|extensions|apps)\/[^/]+\/src\//.test(rel)) {
      if (INLINE_TEST_ATTR_RE.test(normalized)) {
        errors.push(`${rel}: inline #[cfg(test)] / #[test] forbidden in src/; place tests under <pkg>/tests/`);
      }
      if (!ALLOWED_STD_ENV_SRC_RE.test(rel) && DIRECT_STD_ENV_RE.test(normalized)) {
        errors.push(
          `${rel}: direct std::env::var* forbidden outside {apps,extensions}/*/src/env.rs (route through the crate's env registry or pass an injectable lookup closure)`
        );
      }
    }
  }

  return { errors, count: rustFiles.length };
}

async function main() {
  const repoRoot = path.resolve(process.argv[2] ?? '.');
  const { errors, count } = await verifyRustHygiene(repoRoot);
  if (errors.length > 0) {
    for (const err of errors) console.error(`verify-rust-hygiene: ${err}`);
    process.exit(1);
  }
  console.log(`verify-rust-hygiene: OK (${count} files)`);
}

const isMain =
  process.argv[1] &&
  pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url;
if (isMain) {
  main().catch((err) => {
    console.error(`verify-rust-hygiene: fatal ${err.message}`);
    process.exit(2);
  });
}
