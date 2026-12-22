#!/usr/bin/env node
// verify-rust-hygiene.mjs — Rust source, manifest, and security hygiene gate.
// Enforces workspace invariants across `crates/`, `extensions/` (including multi-level trees), and `apps/`:
// 1. Every `.rs` file must begin with the canonical MPL-2.0 license header.
// 2. Production `src/**/*.rs` files must never contain inline `#[cfg(test)]`, `#[test]`, or
//    `#[tokio::test]` blocks (because `[lib] test = false` would silently leave dead uncompiled code).
// 3. Direct `std::env` access (`use std::env` or `std::env::{var*, current_exe, current_dir,
//    temp_dir, args*, set_var, remove_var, split_paths}`) in production `src/` is restricted strictly
//    to each executable's `{apps/*,extensions/**}/src/env.rs` registry (plus `crates/oracle/src/catalog.rs`).
// 4. Every package containing `src/main.rs` or `src/bin/*.rs` must own a `src/env.rs` exporting
//    `pub const ENV_SPECS`.
// 5. Production `src/` outside `crates/storage` must never define `pub struct InMemory*` test doubles;
//    and `#[derive(...Debug...)]` structs must not expose raw secret/token/private_key fields
//    (unless explicitly opted out with `// hygiene: allow-debug-secret`).
// 6. Every library package (`src/lib.rs`) must declare `[lib] test = false` in `Cargo.toml`, and
//    library crates under `crates/*` (except `crates/sdk`) must not depend on `tracing-subscriber`
//    in production dependencies.
// 7. Layering invariants in production `[dependencies]` (excluding `[dev-dependencies]`):
//    - `crates/sdk` must not depend on `kernel` or `axum`.
//    - Client apps under `apps/*` (except `apps/server`) and `extensions/*` must not depend
//      directly on `gateway` or `kernel` (all client apps and extensions consume O-Machine
//      through `crates/sdk`).
// 8. O-Machine environment variables declared in production `src/` must use the full `OMACHINE_*`
//    prefix (never abbreviated `OM_*` env constants or literals).
// 9. Extension ecosystem invariants (ADR 0028):
//    - Every first-party `extensions/*/extension.toml` must declare `schema_version = 2`,
//      `protocol = "om-ext/1"`, `api_level >= 1`, `package = "omachine/<dir>"`, no legacy
//      `[extension].id`, and strictly `$self`-templated `control_provide`, `signal_emit`, and
//      `config.test_action`.
//    - `scripts/build-extension-bundle.mjs` protocol/schema constants must stay 1:1 aligned with
//      `crates/proto/src/wire.rs` and `crates/proto/src/extension/mod.rs`.
import { readdir, readFile, stat } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';
import { parseExtensionManifestToml } from './build-extension-bundle.mjs';

const MPL_HEADER_PREFIX =
  '// This Source Code Form is subject to the terms of the Mozilla Public\n' +
  '// License, v. 2.0. If a copy of the MPL was not distributed with this\n' +
  '// file, You can obtain one at https://mozilla.org/MPL/2.0/.';

const INLINE_TEST_ATTR_RE = /#\s*\[\s*(?:cfg\s*\(\s*test\s*\)|(?:tokio::)?test\b)/;
const DIRECT_STD_ENV_RE =
  /\b(?:use\s+std::env\b|std::env::(?:var(?:_os|s|s_os)?|current_exe|current_dir|temp_dir|args(?:_os)?|set_var|remove_var|split_paths)\b)/;
const PROD_SRC_RE = /^(?:crates\/[^/]+\/src\/|(?:apps|extensions)\/(?:[^/]+\/)*src\/)/;
const ALLOWED_STD_ENV_SRC_RE =
  /^(?:apps\/(?:[^/]+\/)*src\/env\.rs|extensions\/(?:[^/]+\/)*src\/env\.rs|crates\/oracle\/src\/catalog\.rs)$/;
const FORBIDDEN_LIB_ENV_SRC_RE = /^apps\/(?:homie\/core|roamie\/(?:core|ffi))\/src\/env\.rs$/;
const IN_MEMORY_STRUCT_RE = /\bpub(?:\s*\([^)]*\))?\s+struct\s+InMemory\w*\b/;
const ENV_SPECS_EXPORT_RE = /\bpub\s+const\s+ENV_SPECS\b/;
const ABBREVIATED_OM_ENV_RE =
  /(?:\bconst\s+OM_[A-Z0-9_]+\s*:\s*&str\b|["`$]OM_[A-Z0-9_]+\b)/;

// Secret-bearing field names that must not appear inside `#[derive(...Debug...)]` structs.
const SENSITIVE_FIELD_NAME_RE =
  /^(?:secret|token|password|api_key|private_key|signing_key|recovery_key|bearer|bearer_token|access_token|refresh_token|client_secret|oauth_client_secret|secret_env|secret_headers|secret_value|raw_token|raw_secret|auth_token|ephemeral_token)$|(?:_(?:secret|private_key|signing_key|recovery_key|api_key|password|access_token|refresh_token|bearer_token))$/;

const SAFE_TYPE_HINT_RE =
  /^(?:bool|usize|isize|u8|u16|u32|u64|u128|i8|i16|i32|i64|i128|f32|f64|PathBuf|CancelToken|StoredToken|SigningKeySecret|RecoveryKey|Arc\s*<\s*dyn\b|Option\s*<\s*(?:bool|usize|u64|i64|PathBuf|CancelToken|StoredToken|SigningKeySecret|RecoveryKey)\s*>)$/;

async function collectFiles(dir, predicate, out = []) {
  let entries;
  try {
    entries = await readdir(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  entries.sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    if (
      entry.name === 'target' ||
      entry.name === 'node_modules' ||
      entry.name === 'dist' ||
      entry.name.startsWith('.')
    ) {
      continue;
    }
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      await collectFiles(full, predicate, out);
    } else if (entry.isFile() && predicate(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

async function isFile(filePath) {
  try {
    return (await stat(filePath)).isFile();
  } catch {
    return false;
  }
}

async function hasBinFiles(binDir) {
  let entries;
  try {
    entries = await readdir(binDir, { withFileTypes: true });
  } catch {
    return false;
  }
  return entries.some((e) => e.isFile() && e.name.endsWith('.rs'));
}

function stripLineComment(line) {
  const idx = line.indexOf('//');
  return idx >= 0 ? line.slice(0, idx) : line;
}

/**
 * Checks `#[derive(...Debug...)]` structs for raw secret/token/private_key fields.
 * Supports explicit opt-out via `// hygiene: allow-debug-secret` on the struct attribute block
 * or on the individual field line.
 */
function checkDerivedDebugSecrets(rel, content) {
  const violations = [];
  const lines = content.split('\n');

  for (let i = 0; i < lines.length; i += 1) {
    if (!/#\s*\[\s*derive\s*\([^)]*\bDebug\b[^)]*\)\s*\]/.test(lines[i])) {
      continue;
    }

    // Scan forward across consecutive attributes/doc-comments to find the attached item.
    let allowStruct = /hygiene:\s*allow-debug-secret/.test(lines[i]);
    let j = i + 1;
    while (j < lines.length) {
      const trimmed = lines[j].trim();
      if (/hygiene:\s*allow-debug-secret/.test(lines[j])) {
        allowStruct = true;
      }
      if (
        trimmed === '' ||
        trimmed.startsWith('//') ||
        trimmed.startsWith('#[') ||
        trimmed.endsWith(']')
      ) {
        j += 1;
        continue;
      }
      break;
    }

    if (j >= lines.length) continue;
    const headerLine = stripLineComment(lines[j]);
    const structMatch = headerLine.match(/\bstruct\s+([A-Za-z_][A-Za-z0-9_]*)\b/);
    if (!structMatch) continue;
    if (allowStruct) continue;

    // Locate the struct body `{ ... }` (skip tuple or unit structs ending with `;`).
    let openLine = j;
    let foundBrace = headerLine.includes('{');
    if (!foundBrace && headerLine.includes(';')) continue;
    while (!foundBrace && openLine + 1 < lines.length) {
      openLine += 1;
      const code = stripLineComment(lines[openLine]);
      if (code.includes('{')) {
        foundBrace = true;
        break;
      }
      if (code.includes(';')) break;
    }
    if (!foundBrace) continue;

    let depth = 0;
    for (let k = openLine; k < lines.length; k += 1) {
      const rawLine = lines[k];
      const code = stripLineComment(rawLine);
      const prevDepth = depth;
      for (const ch of code) {
        if (ch === '{') depth += 1;
        else if (ch === '}') depth -= 1;
      }

      if (prevDepth === 1 && !/hygiene:\s*allow-debug-secret/.test(rawLine)) {
        const trimmedCode = code.trim();
        if (!trimmedCode.startsWith('#[')) {
          const fieldMatch = trimmedCode.match(
            /^(?:pub(?:\s*\([^)]*\))?\s+)?([a-z_][a-z0-9_]*)\s*:\s*([^,}]+)/
          );
          if (fieldMatch) {
            const fieldName = fieldMatch[1];
            const fieldType = fieldMatch[2].trim();
            if (
              SENSITIVE_FIELD_NAME_RE.test(fieldName) &&
              !SAFE_TYPE_HINT_RE.test(fieldType)
            ) {
              violations.push(
                `${rel}:${k + 1}: struct \`${structMatch[1]}\` derives Debug with sensitive field \`${fieldName}: ${fieldType}\` (implement manual redacted Debug, wrap in a redacted type, or annotate \`// hygiene: allow-debug-secret\` if non-secret)`
              );
            }
          }
        }
      }

      if (depth <= 0) break;
    }
  }

  return violations;
}

function checkCargoTomlHygiene(rel, tomlText, hasLibRs) {
  const errors = [];

  // Split sections so `[dev-dependencies]` is cleanly separated from production dependencies.
  const sections = [];
  let currentHeader = '';
  let currentLines = [];
  for (const line of tomlText.split('\n')) {
    const trimmed = line.trim();
    const headerMatch = trimmed.match(/^\[([^\]]+)\]$/);
    if (headerMatch) {
      sections.push({ header: currentHeader, lines: currentLines });
      currentHeader = headerMatch[1].trim();
      currentLines = [];
    } else {
      currentLines.push(line);
    }
  }
  sections.push({ header: currentHeader, lines: currentLines });

  if (hasLibRs) {
    const libSection = sections.find((s) => s.header === 'lib');
    const hasTestFalse =
      libSection &&
      libSection.lines.some((line) => /^\s*test\s*=\s*false\b/.test(line));
    if (!hasTestFalse) {
      errors.push(`${rel}: library package with src/lib.rs must declare [lib] test = false`);
    }
  }

  const prodDeps = new Set();
  for (const sec of sections) {
    if (sec.header === 'dependencies' || sec.header.endsWith('.dependencies')) {
      for (const rawLine of sec.lines) {
        const line = stripLineComment(rawLine);
        const keyMatch = line.match(/^\s*([A-Za-z0-9_-]+)\s*(?:=|\.)/);
        if (keyMatch) prodDeps.add(keyMatch[1]);
        const pkgMatch = line.match(/\bpackage\s*=\s*"([A-Za-z0-9_-]+)"/);
        if (pkgMatch) prodDeps.add(pkgMatch[1]);
      }
    }
  }

  const pkgRelDir = path.posix.dirname(rel);
  if (pkgRelDir.startsWith('crates/') && pkgRelDir !== 'crates/sdk') {
    if (prodDeps.has('tracing-subscriber')) {
      errors.push(
        `${rel}: library crate under crates/* (except crates/sdk) must not depend on tracing-subscriber`
      );
    }
  }

  if (pkgRelDir === 'crates/sdk') {
    for (const forbidden of ['kernel', 'axum']) {
      if (prodDeps.has(forbidden)) {
        errors.push(
          `${rel}: crates/sdk must not depend on '${forbidden}' in production dependencies`
        );
      }
    }
  }

  if (
    (pkgRelDir.startsWith('apps/') && pkgRelDir !== 'apps/server') ||
    pkgRelDir.startsWith('extensions/')
  ) {
    for (const forbidden of ['gateway', 'kernel']) {
      if (prodDeps.has(forbidden)) {
        errors.push(
          `${rel}: ${pkgRelDir} must not depend directly on '${forbidden}' in production dependencies (use crates/sdk instead)`
        );
      }
    }
  }

  return errors;
}

export async function verifyRustHygiene(repoRoot) {
  const rustFiles = [];
  const cargoTomls = [];
  for (const rootName of ['crates', 'extensions', 'apps']) {
    const absRoot = path.join(repoRoot, rootName);
    await collectFiles(absRoot, (name) => name.endsWith('.rs'), rustFiles);
    await collectFiles(absRoot, (name) => name === 'Cargo.toml', cargoTomls);
  }
  const errors = [];

  for (const absPath of rustFiles) {
    const rel = path.relative(repoRoot, absPath).split(path.sep).join('/');
    const raw = await readFile(absPath, 'utf8');
    const normalized = raw.replace(/\r\n/g, '\n');

    if (!normalized.startsWith(MPL_HEADER_PREFIX)) {
      errors.push(`${rel}: missing canonical MPL-2.0 license header`);
    }

    if (PROD_SRC_RE.test(rel)) {
      if (INLINE_TEST_ATTR_RE.test(normalized)) {
        errors.push(
          `${rel}: inline #[cfg(test)] / #[test] forbidden in src/; place tests under <pkg>/tests/`
        );
      }
      if (
        (!ALLOWED_STD_ENV_SRC_RE.test(rel) || FORBIDDEN_LIB_ENV_SRC_RE.test(rel)) &&
        DIRECT_STD_ENV_RE.test(normalized)
      ) {
        errors.push(
          `${rel}: direct std::env access forbidden outside {apps/*,extensions/**}/src/env.rs (route through the crate's env registry or pass an injectable lookup closure)`
        );
      }
      if (!rel.startsWith('crates/storage/src/') && IN_MEMORY_STRUCT_RE.test(normalized)) {
        errors.push(
          `${rel}: production src/ outside crates/storage must not define \`InMemory*\` test doubles (move into tests/common/)`
        );
      }
      if (ABBREVIATED_OM_ENV_RE.test(normalized)) {
        errors.push(
          `${rel}: abbreviated \`OM_*\` environment variable name forbidden; use the canonical full \`OMACHINE_*\` prefix`
        );
      }
      errors.push(...checkDerivedDebugSecrets(rel, normalized));
    }
  }

  for (const absCargo of cargoTomls) {
    const pkgDir = path.dirname(absCargo);
    const relCargo = path.relative(repoRoot, absCargo).split(path.sep).join('/');
    const tomlText = (await readFile(absCargo, 'utf8')).replace(/\r\n/g, '\n');

    const hasLibRs = await isFile(path.join(pkgDir, 'src', 'lib.rs'));
    const hasMainRs = await isFile(path.join(pkgDir, 'src', 'main.rs'));
    const hasBins = await hasBinFiles(path.join(pkgDir, 'src', 'bin'));

    errors.push(...checkCargoTomlHygiene(relCargo, tomlText, hasLibRs));

    if (hasMainRs || hasBins) {
      const envRsPath = path.join(pkgDir, 'src', 'env.rs');
      const relEnvRs = path.relative(repoRoot, envRsPath).split(path.sep).join('/');
      if (!(await isFile(envRsPath))) {
        errors.push(
          `${relCargo}: executable package must define ${relEnvRs} exporting \`pub const ENV_SPECS\``
        );
      } else {
        const envText = await readFile(envRsPath, 'utf8');
        if (!ENV_SPECS_EXPORT_RE.test(envText)) {
          errors.push(
            `${relEnvRs}: executable env registry must export \`pub const ENV_SPECS\``
          );
        }
      }
    }
  }

  errors.push(...(await verifyExtensionEcosystemHygiene(repoRoot)));

  return { errors, count: rustFiles.length };
}

async function verifyExtensionEcosystemHygiene(repoRoot) {
  const errors = [];
  const wireSrc = await readFile(path.join(repoRoot, 'crates/proto/src/wire.rs'), 'utf8');
  const extModSrc = await readFile(
    path.join(repoRoot, 'crates/proto/src/extension/mod.rs'),
    'utf8',
  );
  const bundlerSrc = await readFile(
    path.join(repoRoot, 'scripts/build-extension-bundle.mjs'),
    'utf8',
  );

  const extractRustConst = (src, name, isString) => {
    const re = isString
      ? new RegExp(`pub const ${name}:\\s*&str\\s*=\\s*"([^"]+)"`)
      : new RegExp(`pub const ${name}:\\s*u32\\s*=\\s*(\\d+)`);
    const m = src.match(re);
    return m ? (isString ? m[1] : Number.parseInt(m[1], 10)) : null;
  };
  const extractJsConst = (src, name, isString) => {
    const re = isString
      ? new RegExp(`const ${name}\\s*=\\s*'([^']+)'`)
      : new RegExp(`const ${name}\\s*=\\s*(\\d+)`);
    const m = src.match(re);
    return m ? (isString ? m[1] : Number.parseInt(m[1], 10)) : null;
  };

  const expectedProtocol = extractRustConst(wireSrc, 'EXTENSION_PROTOCOL_VERSION', true);
  const expectedApiLevel = extractRustConst(wireSrc, 'EXTENSION_API_LEVEL', false);
  const expectedManifestVer = extractRustConst(extModSrc, 'EXTENSION_MANIFEST_SCHEMA_VERSION', false);
  const expectedRegistryVer = extractRustConst(extModSrc, 'REGISTRY_SCHEMA_VERSION', false);

  for (const [name, expected, isStr] of [
    ['EXTENSION_PROTOCOL_VERSION', expectedProtocol, true],
    ['EXTENSION_API_LEVEL', expectedApiLevel, false],
    ['EXTENSION_MANIFEST_SCHEMA_VERSION', expectedManifestVer, false],
    ['REGISTRY_SCHEMA_VERSION', expectedRegistryVer, false],
  ]) {
    const actual = extractJsConst(bundlerSrc, name, isStr);
    if (expected === null || actual !== expected) {
      errors.push(
        `scripts/build-extension-bundle.mjs: constant ${name} (${String(actual)}) drifted from crates/proto (${String(expected)})`,
      );
    }
  }

  const extRoot = path.join(repoRoot, 'extensions');
  const manifests = await collectFiles(extRoot, (name) => name === 'extension.toml');
  const selfTemplateRe = /^\$self(?:-[a-z0-9][a-z0-9-]*)?$/;
  for (const absManifest of manifests) {
    const rel = path.relative(repoRoot, absManifest).split(path.sep).join('/');
    const dirName = path.basename(path.dirname(absManifest));
    let doc;
    try {
      doc = parseExtensionManifestToml(await readFile(absManifest, 'utf8'));
    } catch (err) {
      errors.push(`${rel}: failed to parse extension.toml: ${err.message}`);
      continue;
    }
    if (doc.schema_version !== expectedManifestVer) {
      errors.push(`${rel}: schema_version must be ${expectedManifestVer} (got ${String(doc.schema_version)})`);
    }
    const ext = doc.extension ?? {};
    if (ext.id !== undefined) {
      errors.push(`${rel}: legacy [extension].id is forbidden; use [extension].package`);
    }
    const expectedPkg = `omachine/${dirName}`;
    if (ext.package !== expectedPkg) {
      errors.push(`${rel}: [extension].package must be '${expectedPkg}' (got '${String(ext.package)}')`);
    }
    if (ext.protocol !== expectedProtocol) {
      errors.push(`${rel}: [extension].protocol must be '${expectedProtocol}' (got '${String(ext.protocol)}')`);
    }
    if (!Number.isInteger(ext.api_level) || ext.api_level < 1 || ext.api_level > expectedApiLevel) {
      errors.push(`${rel}: [extension].api_level must be in 1..=${expectedApiLevel}`);
    }
    const perms = doc.permissions ?? {};
    for (const field of ['control_provide', 'signal_emit']) {
      for (const ns of perms[field] ?? []) {
        if (typeof ns !== 'string' || !selfTemplateRe.test(ns)) {
          errors.push(
            `${rel}: [permissions].${field} entry '${String(ns)}' must use '$self' or '$self-<suffix>' template`,
          );
        }
      }
    }
    const testAction = doc.config?.test_action;
    if (testAction !== undefined) {
      const dot = typeof testAction === 'string' ? testAction.indexOf('.') : -1;
      const ns = dot > 0 ? testAction.slice(0, dot) : '';
      if (!selfTemplateRe.test(ns)) {
        errors.push(
          `${rel}: [config].test_action '${String(testAction)}' must use '$self.<action>' or '$self-<suffix>.<action>'`,
        );
      }
    }
  }
  return errors;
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
