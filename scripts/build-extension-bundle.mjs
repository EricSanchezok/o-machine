#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// build-extension-bundle.mjs — zero-dependency O-Machine extension packager,
// Ed25519 signer, and static `registry.json` v2 index generator.
//
// Uses pure-Node deterministic POSIX ustar `.tar` + `node:zlib` gzip compression +
// `node:crypto` Ed25519 signing so archives and signatures are identical across
// Linux, macOS, and Windows and verify strictly against `crates/proto` (`verify`).
//
// Subcommands:
//   keygen [--out-seed <file>] [--json]
//   pack   --ext-dir <dir> --platform <os-arch> --target-dir <dir> --out-dir <dir>
//          [--key-id <id> (--signing-key <b64url-or-file> | --signing-key-env <VAR>)]
//   index  --input-dir <dir> --out <registry.json> [--base-url <url>] [--checksums <SHA256SUMS>]
//          [--sequence <u64>] [--ttl-days <days>]
//          [--key-id <id> (--signing-key <b64url-or-file> | --signing-key-env <VAR>)]
//   verify --registry <registry.json> --key-id <id> --public-key <b64url>
//          [--dir <release-files>] [--expected-extensions <N>]

import {
  createHash,
  createPrivateKey,
  createPublicKey,
  generateKeyPairSync,
  sign as cryptoSign,
  verify as cryptoVerify,
} from 'node:crypto';
import {
  chmod,
  copyFile,
  mkdir,
  readdir,
  readFile,
  stat,
  writeFile,
} from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const REGISTRY_SCHEMA_VERSION = 2;
const EXTENSION_MANIFEST_SCHEMA_VERSION = 2;
const EXTENSION_PROTOCOL_VERSION = 'om-ext/1';
const EXTENSION_API_LEVEL = 1;

const DOMAIN_REGISTRY_V1 = 'omachine-ext-registry-v1';
const DOMAIN_BUNDLE_V1 = 'omachine-ext-bundle-v1';
const DOMAIN_CLI_V1 = 'omachine-ext-cli-v1';
const BUNDLE_SIGNATURE_SCHEMA_VERSION = 1;

// RFC 8410 PKCS#8 / SPKI DER prefixes for raw 32-byte Ed25519 keys.
const ED25519_PKCS8_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex');
const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');

function parseArgs(argv) {
  const [subcommand, ...rest] = argv;
  const flags = {};
  for (let i = 0; i < rest.length; i += 1) {
    const token = rest[i];
    if (!token.startsWith('--')) {
      throw new Error(`unexpected positional argument '${token}'`);
    }
    const eq = token.indexOf('=');
    if (eq !== -1) {
      flags[token.slice(2, eq)] = token.slice(eq + 1);
      continue;
    }
    const key = token.slice(2);
    const next = rest[i + 1];
    if (next === undefined || next.startsWith('--')) {
      flags[key] = true;
    } else {
      flags[key] = next;
      i += 1;
    }
  }
  return { subcommand, flags };
}

function requireFlag(flags, key) {
  const val = flags[key];
  if (typeof val !== 'string' || !val.trim()) {
    throw new Error(`missing required flag --${key}`);
  }
  return val.trim();
}

function stripTomlComment(line) {
  let inDouble = false;
  let inSingle = false;
  let escaped = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (inDouble) {
      if (escaped) {
        escaped = false;
      } else if (ch === '\\') {
        escaped = true;
      } else if (ch === '"') {
        inDouble = false;
      }
      continue;
    }
    if (inSingle) {
      if (ch === '\'') {
        inSingle = false;
      }
      continue;
    }
    if (ch === '"') {
      inDouble = true;
    } else if (ch === '\'') {
      inSingle = true;
    } else if (ch === '#') {
      return line.slice(0, i);
    }
  }
  return line;
}

function unclosedContainerDepth(text) {
  let depth = 0;
  let inDouble = false;
  let inSingle = false;
  let escaped = false;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (inDouble) {
      if (escaped) {
        escaped = false;
      } else if (ch === '\\') {
        escaped = true;
      } else if (ch === '"') {
        inDouble = false;
      }
      continue;
    }
    if (inSingle) {
      if (ch === '\'') {
        inSingle = false;
      }
      continue;
    }
    if (ch === '"') {
      inDouble = true;
    } else if (ch === '\'') {
      inSingle = true;
    } else if (ch === '[' || ch === '{') {
      depth += 1;
    } else if (ch === ']' || ch === '}') {
      depth -= 1;
    }
  }
  return depth;
}

function splitTomlPath(rawPath) {
  const parts = [];
  let pos = 0;
  const len = rawPath.length;
  while (pos < len) {
    while (pos < len && /\s/.test(rawPath[pos])) pos += 1;
    if (pos >= len) break;
    if (rawPath[pos] === '"' || rawPath[pos] === '\'') {
      const { value, next } = parseTomlStringAt(rawPath, pos);
      parts.push(value);
      pos = next;
    } else {
      const start = pos;
      while (pos < len && rawPath[pos] !== '.' && !/\s/.test(rawPath[pos])) pos += 1;
      parts.push(rawPath.slice(start, pos));
    }
    while (pos < len && /\s/.test(rawPath[pos])) pos += 1;
    if (pos < len) {
      if (rawPath[pos] !== '.') {
        throw new Error(`invalid TOML path '${rawPath}'`);
      }
      pos += 1;
    }
  }
  if (parts.length === 0) {
    throw new Error(`empty TOML path '${rawPath}'`);
  }
  return parts;
}

function parseTomlStringAt(src, start) {
  const quote = src[start];
  if (quote === '\'') {
    const end = src.indexOf('\'', start + 1);
    if (end === -1) {
      throw new Error(`unterminated TOML literal string: ${src.slice(start)}`);
    }
    return { value: src.slice(start + 1, end), next: end + 1 };
  }
  let pos = start + 1;
  let escaped = false;
  while (pos < src.length) {
    const ch = src[pos];
    if (escaped) {
      escaped = false;
    } else if (ch === '\\') {
      escaped = true;
    } else if (ch === '"') {
      return { value: JSON.parse(src.slice(start, pos + 1)), next: pos + 1 };
    }
    pos += 1;
  }
  throw new Error(`unterminated TOML string: ${src.slice(start)}`);
}

function parseTomlValueAt(src, start) {
  let pos = start;
  const skipWs = () => {
    while (pos < src.length && /\s/.test(src[pos])) pos += 1;
  };
  skipWs();
  if (pos >= src.length) {
    throw new Error(`unexpected end of TOML value: ${src}`);
  }
  const ch = src[pos];
  if (ch === '"' || ch === '\'') {
    return parseTomlStringAt(src, pos);
  }
  if (ch === '[') {
    pos += 1;
    const items = [];
    skipWs();
    while (pos < src.length && src[pos] !== ']') {
      const parsed = parseTomlValueAt(src, pos);
      items.push(parsed.value);
      pos = parsed.next;
      skipWs();
      if (src[pos] === ',') {
        pos += 1;
        skipWs();
      } else if (src[pos] !== ']') {
        throw new Error(`expected ',' or ']' in TOML array: ${src}`);
      }
    }
    if (src[pos] !== ']') {
      throw new Error(`unterminated TOML array: ${src}`);
    }
    return { value: items, next: pos + 1 };
  }
  if (ch === '{') {
    pos += 1;
    const obj = {};
    skipWs();
    while (pos < src.length && src[pos] !== '}') {
      let key;
      if (src[pos] === '"' || src[pos] === '\'') {
        const parsedKey = parseTomlStringAt(src, pos);
        key = parsedKey.value;
        pos = parsedKey.next;
      } else {
        const keyStart = pos;
        while (pos < src.length && !/[\s=}]/.test(src[pos])) pos += 1;
        key = src.slice(keyStart, pos);
      }
      if (!key) {
        throw new Error(`empty key in TOML inline table: ${src}`);
      }
      skipWs();
      if (src[pos] !== '=') {
        throw new Error(`expected '=' after '${key}' in TOML inline table: ${src}`);
      }
      pos += 1;
      const parsedVal = parseTomlValueAt(src, pos);
      obj[key] = parsedVal.value;
      pos = parsedVal.next;
      skipWs();
      if (src[pos] === ',') {
        pos += 1;
        skipWs();
      } else if (src[pos] !== '}') {
        throw new Error(`expected ',' or '}' in TOML inline table: ${src}`);
      }
    }
    if (src[pos] !== '}') {
      throw new Error(`unterminated TOML inline table: ${src}`);
    }
    return { value: obj, next: pos + 1 };
  }

  const tokenStart = pos;
  while (pos < src.length && !/[\s,\]}]/.test(src[pos])) pos += 1;
  const token = src.slice(tokenStart, pos);
  if (token === 'true') return { value: true, next: pos };
  if (token === 'false') return { value: false, next: pos };
  const cleanNum = token.replace(/_/g, '');
  if (/^[+-]?\d+$/.test(cleanNum)) {
    return { value: Number.parseInt(cleanNum, 10), next: pos };
  }
  if (/^[+-]?(?:\d+\.\d+|\d+(?:\.\d+)?[eE][+-]?\d+)$/.test(cleanNum)) {
    const parsedNum = Number.parseFloat(cleanNum);
    if (!Number.isFinite(parsedNum)) {
      throw new Error(`non-finite TOML number: ${token}`);
    }
    return { value: parsedNum, next: pos };
  }
  throw new Error(`unsupported TOML value: ${token}`);
}

function parseTomlValue(raw) {
  const { value, next } = parseTomlValueAt(raw, 0);
  if (raw.slice(next).trim().length > 0) {
    throw new Error(`trailing tokens in TOML value: ${raw}`);
  }
  return value;
}

function resolveTableTarget(doc, parts, isArrayTable) {
  let current = doc;
  for (let idx = 0; idx < parts.length - 1; idx += 1) {
    const seg = parts[idx];
    if (current[seg] === undefined) {
      current[seg] = {};
    } else if (Array.isArray(current[seg])) {
      current = current[seg][current[seg].length - 1];
      continue;
    }
    current = current[seg];
  }
  const leaf = parts[parts.length - 1];
  if (isArrayTable) {
    if (!Array.isArray(current[leaf])) {
      current[leaf] = [];
    }
    const item = {};
    current[leaf].push(item);
    return item;
  }
  if (current[leaf] === undefined) {
    current[leaf] = {};
  }
  return current[leaf];
}

/**
 * Parses O-Machine's canonical `extension.toml` structure without external dependencies,
 * including `[table.subtable]`, `[[array.of.tables]]` (e.g. `[[config.fields]]`),
 * floating-point numbers, and inline tables (`visible_when = { ... }`).
 */
export function parseExtensionManifestToml(source) {
  const doc = {};
  let currentTable = doc;
  const lines = source.replace(/\r\n/g, '\n').split('\n');

  for (let i = 0; i < lines.length; i += 1) {
    const line = stripTomlComment(lines[i]).trim();
    if (!line) continue;

    if (line.startsWith('[[') && line.endsWith(']]')) {
      const parts = splitTomlPath(line.slice(2, -2).trim());
      currentTable = resolveTableTarget(doc, parts, true);
      continue;
    }

    if (line.startsWith('[') && line.endsWith(']')) {
      const parts = splitTomlPath(line.slice(1, -1).trim());
      currentTable = resolveTableTarget(doc, parts, false);
      continue;
    }

    const eq = line.indexOf('=');
    if (eq === -1) {
      throw new Error(`invalid TOML line ${i + 1}: ${line}`);
    }
    const keyParts = splitTomlPath(line.slice(0, eq).trim());
    let rawVal = line.slice(eq + 1).trim();

    while (unclosedContainerDepth(rawVal) > 0) {
      i += 1;
      if (i >= lines.length) {
        throw new Error(`unterminated TOML array or inline table for '${keyParts.join('.')}'`);
      }
      const nextPart = stripTomlComment(lines[i]).trim();
      if (nextPart) {
        rawVal += ' ' + nextPart;
      }
    }

    const val = parseTomlValue(rawVal);
    let target = currentTable;
    for (let idx = 0; idx < keyParts.length - 1; idx += 1) {
      const seg = keyParts[idx];
      if (target[seg] === undefined) {
        target[seg] = {};
      }
      target = target[seg];
    }
    target[keyParts[keyParts.length - 1]] = val;
  }
  return doc;
}

/**
 * Serializes any JSON value with recursively lexicographically sorted object keys and zero
 * insignificant whitespace, matching `crates/proto/src/extension/trust.rs::canonical_json_bytes`.
 */
export function canonicalJsonString(value) {
  if (value === null || typeof value !== 'object') {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map(canonicalJsonString).join(',')}]`;
  }
  const keys = Object.keys(value).sort();
  const pairs = [];
  for (const key of keys) {
    if (value[key] === undefined) continue;
    pairs.push(`${JSON.stringify(key)}:${canonicalJsonString(value[key])}`);
  }
  return `{${pairs.join(',')}}`;
}

function bundleSigningPayload(pkg, version, platform, archiveSha256, manifestSha256) {
  return Buffer.from(
    `${DOMAIN_BUNDLE_V1}\npackage=${pkg}\nversion=${version}\nplatform=${platform}\narchive_sha256=${archiveSha256.toLowerCase()}\nmanifest_sha256=${manifestSha256.toLowerCase()}\n`,
    'utf8',
  );
}

function cliSigningPayload(pkg, version, platform, cliSha256) {
  return Buffer.from(
    `${DOMAIN_CLI_V1}\npackage=${pkg}\nversion=${version}\nplatform=${platform}\ncli_sha256=${cliSha256.toLowerCase()}\n`,
    'utf8',
  );
}

function registrySigningPayload(unsignedIndex) {
  return Buffer.from(`${DOMAIN_REGISTRY_V1}\n${canonicalJsonString(unsignedIndex)}`, 'utf8');
}

async function loadSigningKey(flags) {
  const keyId = typeof flags['key-id'] === 'string' ? flags['key-id'].trim() : '';
  let rawSpec = '';
  if (typeof flags['signing-key'] === 'string' && flags['signing-key'].trim()) {
    rawSpec = flags['signing-key'].trim();
  } else if (typeof flags['signing-key-env'] === 'string' && flags['signing-key-env'].trim()) {
    const envName = flags['signing-key-env'].trim();
    rawSpec = (process.env[envName] ?? '').trim();
  }

  if (!keyId && !rawSpec) {
    return null;
  }
  if (!keyId || !rawSpec) {
    throw new Error('signing requires both --key-id and (--signing-key or non-empty --signing-key-env)');
  }

  let keyText = rawSpec;
  try {
    const s = await stat(rawSpec);
    if (s.isFile()) {
      keyText = (await readFile(rawSpec, 'utf8')).trim();
    }
  } catch {
    // Treat as inline Base64URL-no-pad 32-byte seed or PEM literal.
  }

  let privateKey;
  if (keyText.includes('BEGIN PRIVATE KEY')) {
    privateKey = createPrivateKey(keyText);
  } else {
    const seed = Buffer.from(keyText, 'base64url');
    if (seed.length !== 32) {
      throw new Error(
        `invalid Ed25519 signing key seed length (${seed.length} bytes; expected 32-byte Base64URL-no-pad or PKCS#8 PEM)`,
      );
    }
    privateKey = createPrivateKey({
      key: Buffer.concat([ED25519_PKCS8_PREFIX, seed]),
      format: 'der',
      type: 'pkcs8',
    });
  }
  const pubSpki = createPublicKey(privateKey).export({ format: 'der', type: 'spki' });
  const publicKeyB64 = pubSpki.subarray(-32).toString('base64url');
  return {
    keyId,
    publicKeyB64,
    signB64(payloadBuf) {
      return cryptoSign(null, payloadBuf, privateKey).toString('base64url');
    },
  };
}

function validatePlatformTarget(platform) {
  if (!/^[a-z0-9]+-[a-z0-9_]+$/.test(platform) || platform.length > 48) {
    throw new Error(
      `invalid --platform '${platform}' (expected canonical '<os>-<arch>', e.g. 'linux-x86_64')`,
    );
  }
}

function parsePackageId(raw, manifestPath) {
  if (typeof raw !== 'string' || !/^[a-z0-9][a-z0-9-]*\/[a-z0-9][a-z0-9-]*$/.test(raw)) {
    throw new Error(
      `${manifestPath}: invalid [extension].package '${String(raw)}' (expected '<publisher>/<name>' kebab-case)`,
    );
  }
  const [publisher, name] = raw.split('/');
  const stem = publisher === 'omachine' ? name : `${publisher}-${name}`;
  return { full: raw, publisher, name, stem };
}

async function sha256File(filePath) {
  const bytes = await readFile(filePath);
  const digest = createHash('sha256').update(bytes).digest('hex');
  return { sha256: digest, size_bytes: bytes.length };
}

function sha256Bytes(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

function writeOctalField(header, offset, length, value) {
  const str = value.toString(8).padStart(length - 1, '0');
  if (str.length >= length) {
    throw new Error(`tar field overflow at offset ${offset} for value ${value}`);
  }
  header.write(str, offset, 'ascii');
  header[offset + length - 1] = 0;
}

/**
 * Encodes a deterministic POSIX ustar `.tar` archive from `{ name, mode, data }` entries
 * (`mtime=0`, `uid=0`, `gid=0`), independent of host `tar` binaries or OS permissions.
 */
export function buildDeterministicUstarTar(entries) {
  const chunks = [];
  const sorted = [...entries].sort((a, b) => a.name.localeCompare(b.name));

  for (const entry of sorted) {
    const cleanName = entry.name.replace(/\\/g, '/').replace(/^\/+/, '');
    let nameField = cleanName;
    let prefixField = '';
    if (Buffer.byteLength(cleanName, 'utf8') > 100) {
      const slash = cleanName.lastIndexOf('/');
      if (slash === -1) {
        throw new Error(`tar entry name too long (>100 bytes): ${cleanName}`);
      }
      prefixField = cleanName.slice(0, slash);
      nameField = cleanName.slice(slash + 1);
      if (
        Buffer.byteLength(nameField, 'utf8') > 100 ||
        Buffer.byteLength(prefixField, 'utf8') > 155
      ) {
        throw new Error(`tar entry path exceeds POSIX ustar limits: ${cleanName}`);
      }
    }

    const header = Buffer.alloc(512, 0);
    header.write(nameField, 0, 'utf8');
    writeOctalField(header, 100, 8, entry.mode);
    writeOctalField(header, 108, 8, 0); // uid
    writeOctalField(header, 116, 8, 0); // gid
    writeOctalField(header, 124, 12, entry.data.length);
    writeOctalField(header, 136, 12, 0); // deterministic mtime = 0
    header.fill(0x20, 148, 156); // checksum placeholder spaces
    header[156] = 0x30; // '0' regular file
    header.write('ustar\0', 257, 'ascii');
    header.write('00', 263, 'ascii');
    if (prefixField) {
      header.write(prefixField, 345, 'utf8');
    }

    let sum = 0;
    for (let i = 0; i < 512; i += 1) {
      sum += header[i];
    }
    const cksum = sum.toString(8).padStart(6, '0');
    header.write(cksum, 148, 'ascii');
    header[154] = 0;
    header[155] = 0x20;

    chunks.push(header);
    if (entry.data.length > 0) {
      chunks.push(entry.data);
      const rem = entry.data.length % 512;
      if (rem !== 0) {
        chunks.push(Buffer.alloc(512 - rem, 0));
      }
    }
  }

  chunks.push(Buffer.alloc(1024, 0));
  return Buffer.concat(chunks);
}

function withExeSuffix(relPath, isWindows) {
  if (!isWindows || relPath.toLowerCase().endsWith('.exe')) {
    return relPath;
  }
  return `${relPath}.exe`;
}

function rewriteWindowsManifestPaths(manifestText, serverRel, cliRel) {
  let out = manifestText;
  if (serverRel && !serverRel.toLowerCase().endsWith('.exe')) {
    out = out.replace(`command = "${serverRel}"`, `command = "${serverRel}.exe"`);
  }
  if (cliRel && !cliRel.toLowerCase().endsWith('.exe')) {
    out = out.replace(`cli_command = "${cliRel}"`, `cli_command = "${cliRel}.exe"`);
  }
  return out;
}

function buildPermissionsObject(perms = {}) {
  const out = {};
  for (const field of [
    'upcalls',
    'syscalls',
    'hook_points',
    'control_provide',
    'control_call',
    'control_call_interfaces',
    'signal_emit',
    'inference_models',
  ]) {
    if (Array.isArray(perms[field]) && perms[field].length > 0) {
      out[field] = [...new Set(perms[field])].sort();
    }
  }
  return out;
}

function buildContractsObject(contracts = {}) {
  const out = {};
  for (const field of ['provides', 'requires', 'optional']) {
    if (Array.isArray(contracts[field]) && contracts[field].length > 0) {
      out[field] = [...new Set(contracts[field])].sort();
    }
  }
  if (contracts.recommended_providers && typeof contracts.recommended_providers === 'object') {
    const entries = Object.entries(contracts.recommended_providers).sort(([a], [b]) =>
      a.localeCompare(b),
    );
    if (entries.length > 0) {
      out.recommended_providers = Object.fromEntries(entries);
    }
  }
  return out;
}

async function runKeygen(flags) {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const seed = privateKey.export({ format: 'der', type: 'pkcs8' }).subarray(-32);
  const pub = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
  const seedB64 = seed.toString('base64url');
  const publicKeyB64 = pub.toString('base64url');

  if (typeof flags['out-seed'] === 'string' && flags['out-seed'].trim()) {
    const outPath = path.resolve(flags['out-seed'].trim());
    await mkdir(path.dirname(outPath), { recursive: true });
    await writeFile(outPath, `${seedB64}\n`, { encoding: 'utf8', mode: 0o600 });
    try {
      await chmod(outPath, 0o600);
    } catch {
      // Best-effort on Windows.
    }
  }

  if (flags.json) {
    console.log(
      JSON.stringify(
        {
          public_key: publicKeyB64,
          ...(flags['out-seed'] ? { seed_file: path.resolve(flags['out-seed']) } : { secret_seed: seedB64 }),
        },
        null,
        2,
      ),
    );
  } else {
    console.log(`public_key (register with 'om ext trust add'): ${publicKeyB64}`);
    if (flags['out-seed']) {
      console.log(`secret_seed written (0600): ${path.resolve(flags['out-seed'])}`);
    } else {
      console.log(`secret_seed (store securely as OMACHINE_RELEASE_SIGNING_KEY): ${seedB64}`);
    }
  }
}

async function runPack(flags) {
  const extDir = path.resolve(requireFlag(flags, 'ext-dir'));
  const platform = requireFlag(flags, 'platform');
  const targetDir = path.resolve(requireFlag(flags, 'target-dir'));
  const outDir = path.resolve(requireFlag(flags, 'out-dir'));
  validatePlatformTarget(platform);
  const signer = await loadSigningKey(flags);

  const isWindows = platform.startsWith('windows-');
  const manifestPath = path.join(extDir, 'extension.toml');
  const manifestRaw = await readFile(manifestPath, 'utf8');
  const parsed = parseExtensionManifestToml(manifestRaw);

  const schemaVersion = parsed.schema_version ?? EXTENSION_MANIFEST_SCHEMA_VERSION;
  if (schemaVersion !== EXTENSION_MANIFEST_SCHEMA_VERSION) {
    throw new Error(
      `${manifestPath}: unsupported schema_version ${schemaVersion} (expected ${EXTENSION_MANIFEST_SCHEMA_VERSION})`,
    );
  }

  const ext = parsed.extension ?? {};
  const runtime = parsed.runtime ?? {};
  if (ext.id !== undefined) {
    throw new Error(`${manifestPath}: legacy [extension].id is forbidden in schema v2; use [extension].package`);
  }
  const pkg = parsePackageId(ext.package, manifestPath);
  if (!ext.version) {
    throw new Error(`${manifestPath}: missing [extension].version`);
  }
  const protocol = ext.protocol ?? EXTENSION_PROTOCOL_VERSION;
  if (protocol !== EXTENSION_PROTOCOL_VERSION) {
    throw new Error(
      `${manifestPath}: unsupported protocol '${protocol}' (expected '${EXTENSION_PROTOCOL_VERSION}')`,
    );
  }
  const apiLevel = ext.api_level ?? EXTENSION_API_LEVEL;
  if (!Number.isInteger(apiLevel) || apiLevel < 1) {
    throw new Error(`${manifestPath}: invalid [extension].api_level '${String(apiLevel)}'`);
  }
  if (!runtime.command) {
    throw new Error(`${manifestPath}: missing [runtime].command`);
  }

  const serverRel = withExeSuffix(runtime.command, isWindows);
  const serverBinName = path.basename(serverRel);
  const serverSrcPath = path.join(targetDir, serverBinName);
  await stat(serverSrcPath);
  const serverBytes = await readFile(serverSrcPath);

  let cliRel = null;
  let cliBinName = null;
  let cliSrcPath = null;
  let cliBytes = null;
  if (runtime.cli_command) {
    cliRel = withExeSuffix(runtime.cli_command, isWindows);
    cliBinName = path.basename(cliRel);
    cliSrcPath = path.join(targetDir, cliBinName);
    await stat(cliSrcPath);
    cliBytes = await readFile(cliSrcPath);
  }

  const stagedManifestText = isWindows
    ? rewriteWindowsManifestPaths(manifestRaw, runtime.command, runtime.cli_command)
    : manifestRaw;
  const stagedManifestBuf = Buffer.from(stagedManifestText, 'utf8');
  const manifestSha256 = sha256Bytes(stagedManifestBuf);

  const tarEntries = [
    { name: 'extension.toml', mode: 0o644, data: stagedManifestBuf },
    { name: serverRel, mode: 0o755, data: serverBytes },
  ];
  if (cliRel && cliBytes) {
    tarEntries.push({ name: cliRel, mode: 0o755, data: cliBytes });
  }
  if (signer) {
    const embeddedSig = {
      schema_version: BUNDLE_SIGNATURE_SCHEMA_VERSION,
      package: pkg.full,
      version: ext.version,
      platform,
      manifest_sha256: manifestSha256,
      key_id: signer.keyId,
      signature: signer.signB64(
        bundleSigningPayload(pkg.full, ext.version, platform, 'embedded', manifestSha256),
      ),
    };
    tarEntries.push({
      name: 'SIGNATURE.json',
      mode: 0o644,
      data: Buffer.from(`${JSON.stringify(embeddedSig, null, 2)}\n`, 'utf8'),
    });
  }

  const tarBytes = buildDeterministicUstarTar(tarEntries);
  const gzBytes = gzipSync(tarBytes, { level: 9 });

  await mkdir(outDir, { recursive: true });
  const archiveFilename = `om-ext-${pkg.stem}-${ext.version}-${platform}.tar.gz`;
  const archivePath = path.join(outDir, archiveFilename);
  await writeFile(archivePath, gzBytes);

  const bundleSha256 = sha256Bytes(gzBytes);
  const bundleSig = signer
    ? {
        key_id: signer.keyId,
        signature: signer.signB64(
          bundleSigningPayload(pkg.full, ext.version, platform, bundleSha256, manifestSha256),
        ),
      }
    : {};

  let cliArtifact = null;
  if (cliBinName && cliSrcPath && cliBytes) {
    const cliStem = cliBinName.replace(/\.exe$/i, '');
    const cliOutName = isWindows
      ? `${cliStem}-${ext.version}-${platform}.exe`
      : `${cliStem}-${ext.version}-${platform}`;
    const cliOutPath = path.join(outDir, cliOutName);
    await copyFile(cliSrcPath, cliOutPath);
    if (!isWindows) {
      await chmod(cliOutPath, 0o755);
    }
    const cliSha256 = sha256Bytes(cliBytes);
    const cliSig = signer
      ? {
          key_id: signer.keyId,
          signature: signer.signB64(cliSigningPayload(pkg.full, ext.version, platform, cliSha256)),
        }
      : {};
    cliArtifact = {
      filename: cliOutName,
      sha256: cliSha256,
      size_bytes: cliBytes.length,
      ...cliSig,
    };
  }

  const contracts = buildContractsObject(parsed.contracts);
  const meta = {
    package: pkg.full,
    version: ext.version,
    ...(ext.name ? { name: ext.name } : {}),
    ...(ext.description ? { description: ext.description } : {}),
    protocol,
    api_level: apiLevel,
    ...(Object.keys(contracts).length > 0 ? { contracts } : {}),
    permissions: buildPermissionsObject(parsed.permissions),
    platform,
    bundle: {
      filename: archiveFilename,
      sha256: bundleSha256,
      size_bytes: gzBytes.length,
      manifest_sha256: manifestSha256,
      ...bundleSig,
    },
    ...(cliArtifact ? { cli: cliArtifact } : {}),
  };

  const metaPath = path.join(outDir, `om-ext-${pkg.stem}-${ext.version}-${platform}.meta.json`);
  await writeFile(metaPath, `${JSON.stringify(meta, null, 2)}\n`, 'utf8');
  console.log(
    `packed ${archiveFilename} (${gzBytes.length} bytes, sha256=${bundleSha256}${signer ? `, signed=${signer.keyId}` : ''})`,
  );
}

async function collectFilesRecursive(dir) {
  const out = [];
  const entries = await readdir(dir, { withFileTypes: true });
  for (const entry of entries) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...(await collectFilesRecursive(full)));
    } else if (entry.isFile()) {
      out.push(full);
    }
  }
  return out;
}

function joinArtifactUrl(baseUrl, filename) {
  if (!baseUrl) return filename;
  return `${baseUrl.replace(/\/+$/, '')}/${filename}`;
}

async function runIndex(flags) {
  const inputDir = path.resolve(requireFlag(flags, 'input-dir'));
  const outPath = path.resolve(requireFlag(flags, 'out'));
  const baseUrl = typeof flags['base-url'] === 'string' ? flags['base-url'].trim() : '';
  const checksumsPath =
    typeof flags.checksums === 'string' && flags.checksums.trim()
      ? path.resolve(flags.checksums.trim())
      : null;
  const signer = await loadSigningKey(flags);

  const nowMs = Date.now();
  const sequence =
    typeof flags.sequence === 'string' && flags.sequence.trim()
      ? Number.parseInt(flags.sequence.trim(), 10)
      : Math.floor(nowMs / 1000);
  if (!Number.isInteger(sequence) || sequence < 1) {
    throw new Error(`invalid --sequence '${String(flags.sequence)}' (expected positive integer)`);
  }
  const ttlDays =
    typeof flags['ttl-days'] === 'string' && flags['ttl-days'].trim()
      ? Number.parseInt(flags['ttl-days'].trim(), 10)
      : signer
        ? 90
        : 0;
  if (!Number.isInteger(ttlDays) || ttlDays < 0) {
    throw new Error(`invalid --ttl-days '${String(flags['ttl-days'])}'`);
  }
  const expiresAtMs = ttlDays > 0 ? nowMs + ttlDays * 86_400_000 : 0;

  const allFiles = await collectFilesRecursive(inputDir);
  const metaFiles = allFiles.filter((file) => file.endsWith('.meta.json')).sort();
  if (metaFiles.length === 0) {
    throw new Error(`no *.meta.json fragments found under '${inputDir}'`);
  }

  const byPkgVersion = new Map();
  for (const metaFile of metaFiles) {
    const meta = JSON.parse(await readFile(metaFile, 'utf8'));
    if (!meta.package) {
      throw new Error(`${metaFile}: missing 'package' field (schema v2 required)`);
    }
    const key = `${meta.package}@${meta.version}`;
    let entry = byPkgVersion.get(key);
    if (!entry) {
      entry = {
        package: meta.package,
        version: meta.version,
        ...(meta.name ? { name: meta.name } : {}),
        ...(meta.description ? { description: meta.description } : {}),
        protocol: meta.protocol ?? EXTENSION_PROTOCOL_VERSION,
        api_level: meta.api_level ?? EXTENSION_API_LEVEL,
        ...(meta.contracts ? { contracts: meta.contracts } : {}),
        permissions: meta.permissions ?? {},
        bundles: {},
        cli: {},
      };
      byPkgVersion.set(key, entry);
    }

    if (entry.bundles[meta.platform]) {
      throw new Error(`duplicate bundle metadata for '${key}' platform '${meta.platform}'`);
    }
    const bundleArtifact = {
      url: joinArtifactUrl(baseUrl, meta.bundle.filename),
      sha256: meta.bundle.sha256,
      size_bytes: meta.bundle.size_bytes,
      manifest_sha256: meta.bundle.manifest_sha256,
    };
    if (meta.bundle.key_id && meta.bundle.signature) {
      bundleArtifact.key_id = meta.bundle.key_id;
      bundleArtifact.signature = meta.bundle.signature;
    } else if (signer) {
      bundleArtifact.key_id = signer.keyId;
      bundleArtifact.signature = signer.signB64(
        bundleSigningPayload(
          meta.package,
          meta.version,
          meta.platform,
          meta.bundle.sha256,
          meta.bundle.manifest_sha256,
        ),
      );
    }
    entry.bundles[meta.platform] = bundleArtifact;

    if (meta.cli) {
      const cliArtifact = {
        url: joinArtifactUrl(baseUrl, meta.cli.filename),
        sha256: meta.cli.sha256,
        size_bytes: meta.cli.size_bytes,
      };
      if (meta.cli.key_id && meta.cli.signature) {
        cliArtifact.key_id = meta.cli.key_id;
        cliArtifact.signature = meta.cli.signature;
      } else if (signer) {
        cliArtifact.key_id = signer.keyId;
        cliArtifact.signature = signer.signB64(
          cliSigningPayload(meta.package, meta.version, meta.platform, meta.cli.sha256),
        );
      }
      entry.cli[meta.platform] = cliArtifact;
    }
  }

  const extensions = [...byPkgVersion.values()]
    .sort((a, b) => a.package.localeCompare(b.package) || a.version.localeCompare(b.version))
    .map((entry) => {
      const sortedBundles = Object.fromEntries(
        Object.entries(entry.bundles).sort(([a], [b]) => a.localeCompare(b)),
      );
      const sortedCli = Object.fromEntries(
        Object.entries(entry.cli).sort(([a], [b]) => a.localeCompare(b)),
      );
      const clean = {
        package: entry.package,
        version: entry.version,
        ...(entry.name ? { name: entry.name } : {}),
        ...(entry.description ? { description: entry.description } : {}),
        protocol: entry.protocol,
        api_level: entry.api_level,
        ...(entry.contracts ? { contracts: entry.contracts } : {}),
        permissions: entry.permissions,
        bundles: sortedBundles,
      };
      if (Object.keys(sortedCli).length > 0) {
        clean.cli = sortedCli;
      }
      return clean;
    });

  const index = {
    schema_version: REGISTRY_SCHEMA_VERSION,
    sequence,
    expires_at_ms: expiresAtMs,
    updated_at: new Date(nowMs).toISOString(),
    ...(signer ? { key_id: signer.keyId } : {}),
    extensions,
  };
  if (signer) {
    index.signature = signer.signB64(registrySigningPayload(index));
  }

  await mkdir(path.dirname(outPath), { recursive: true });
  await writeFile(outPath, `${JSON.stringify(index, null, 2)}\n`, 'utf8');
  console.log(
    `wrote ${outPath} (${extensions.length} extension entries, sequence=${sequence}${signer ? `, signed=${signer.keyId}` : ''})`,
  );

  if (checksumsPath) {
    const outResolved = path.resolve(outPath);
    const sumsResolved = path.resolve(checksumsPath);
    const artifactFiles = allFiles
      .filter((file) => {
        const resolved = path.resolve(file);
        return (
          resolved !== outResolved &&
          resolved !== sumsResolved &&
          !file.endsWith('.meta.json') &&
          path.basename(file) !== 'SHA256SUMS' &&
          path.basename(file) !== 'registry.json'
        );
      })
      .sort((a, b) => path.basename(a).localeCompare(path.basename(b)));

    const lines = [];
    for (const file of artifactFiles) {
      const { sha256 } = await sha256File(file);
      lines.push(`${sha256}  ${path.basename(file)}`);
    }
    await mkdir(path.dirname(checksumsPath), { recursive: true });
    await writeFile(checksumsPath, `${lines.join('\n')}\n`, 'utf8');
    console.log(`wrote ${checksumsPath} (${lines.length} artifact checksums)`);
  }
}

function loadVerifyingKey(publicKeyB64) {
  const pub = Buffer.from(publicKeyB64.trim(), 'base64url');
  if (pub.length !== 32) {
    throw new Error(
      `invalid Ed25519 public key length (${pub.length} bytes; expected 32-byte Base64URL-no-pad)`,
    );
  }
  return createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, pub]),
    format: 'der',
    type: 'spki',
  });
}

function verifyEd25519B64(publicKeyObj, payloadBuf, signatureB64, label) {
  if (typeof signatureB64 !== 'string' || !signatureB64.trim()) {
    throw new Error(`${label}: missing Ed25519 signature`);
  }
  const sig = Buffer.from(signatureB64.trim(), 'base64url');
  if (sig.length !== 64) {
    throw new Error(`${label}: invalid Ed25519 signature length (${sig.length} bytes; expected 64)`);
  }
  if (!cryptoVerify(null, payloadBuf, publicKeyObj, sig)) {
    throw new Error(`${label}: Ed25519 signature verification failed`);
  }
}

function artifactFilenameFromUrl(rawUrl) {
  if (typeof rawUrl !== 'string' || !rawUrl.trim()) {
    throw new Error('artifact missing non-empty url');
  }
  const clean = rawUrl.split('?')[0].split('#')[0];
  const base = path.posix.basename(clean);
  if (!base || base === '.' || base === '..') {
    throw new Error(`cannot derive artifact filename from url '${rawUrl}'`);
  }
  return base;
}

async function runVerify(flags) {
  const registryPath = path.resolve(requireFlag(flags, 'registry'));
  const expectedKeyId = requireFlag(flags, 'key-id');
  const publicKeyB64 = requireFlag(flags, 'public-key');
  const artifactsDir =
    typeof flags.dir === 'string' && flags.dir.trim() ? path.resolve(flags.dir.trim()) : null;
  const expectedExtensions =
    typeof flags['expected-extensions'] === 'string' && flags['expected-extensions'].trim()
      ? Number.parseInt(flags['expected-extensions'].trim(), 10)
      : null;

  const publicKeyObj = loadVerifyingKey(publicKeyB64);
  const index = JSON.parse(await readFile(registryPath, 'utf8'));

  if (index.schema_version !== REGISTRY_SCHEMA_VERSION) {
    throw new Error(
      `unsupported registry schema_version '${String(index.schema_version)}' (expected ${REGISTRY_SCHEMA_VERSION})`,
    );
  }
  if (!Number.isInteger(index.sequence) || index.sequence < 1) {
    throw new Error(`invalid registry sequence '${String(index.sequence)}'`);
  }
  if (typeof index.expires_at_ms === 'number' && index.expires_at_ms > 0 && Date.now() > index.expires_at_ms) {
    throw new Error(`registry index already expired at ${index.expires_at_ms} ms`);
  }
  if (index.key_id !== expectedKeyId) {
    throw new Error(`registry key_id '${String(index.key_id)}' != expected '${expectedKeyId}'`);
  }

  const unsignedIndex = { ...index };
  delete unsignedIndex.signature;
  verifyEd25519B64(
    publicKeyObj,
    registrySigningPayload(unsignedIndex),
    index.signature,
    'registry.json envelope',
  );

  if (!Array.isArray(index.extensions) || index.extensions.length === 0) {
    throw new Error('registry.json contains zero extension entries');
  }
  if (expectedExtensions !== null && index.extensions.length !== expectedExtensions) {
    throw new Error(
      `registry.json extension count ${index.extensions.length} != expected ${expectedExtensions}`,
    );
  }

  let verifiedBundles = 0;
  let verifiedClis = 0;
  for (const entry of index.extensions) {
    if (!entry.package || !entry.version) {
      throw new Error('registry entry missing package or version');
    }
    const bundles = entry.bundles ?? {};
    const bundlePlatforms = Object.keys(bundles);
    if (bundlePlatforms.length === 0) {
      throw new Error(`registry entry '${entry.package}@${entry.version}' has no bundles`);
    }
    for (const [platform, bundle] of Object.entries(bundles)) {
      const label = `bundle ${entry.package}@${entry.version} (${platform})`;
      if (bundle.key_id !== expectedKeyId) {
        throw new Error(`${label}: key_id '${String(bundle.key_id)}' != expected '${expectedKeyId}'`);
      }
      verifyEd25519B64(
        publicKeyObj,
        bundleSigningPayload(
          entry.package,
          entry.version,
          platform,
          bundle.sha256,
          bundle.manifest_sha256,
        ),
        bundle.signature,
        label,
      );
      if (artifactsDir) {
        const filePath = path.join(artifactsDir, artifactFilenameFromUrl(bundle.url));
        const actual = await sha256File(filePath);
        if (actual.sha256 !== bundle.sha256.toLowerCase()) {
          throw new Error(`${label}: disk sha256 ${actual.sha256} != registry ${bundle.sha256}`);
        }
        if (actual.size_bytes !== bundle.size_bytes) {
          throw new Error(`${label}: disk size ${actual.size_bytes} != registry ${bundle.size_bytes}`);
        }
      }
      verifiedBundles += 1;
    }

    for (const [platform, cli] of Object.entries(entry.cli ?? {})) {
      const label = `cli ${entry.package}@${entry.version} (${platform})`;
      if (cli.key_id !== expectedKeyId) {
        throw new Error(`${label}: key_id '${String(cli.key_id)}' != expected '${expectedKeyId}'`);
      }
      verifyEd25519B64(
        publicKeyObj,
        cliSigningPayload(entry.package, entry.version, platform, cli.sha256),
        cli.signature,
        label,
      );
      if (artifactsDir) {
        const filePath = path.join(artifactsDir, artifactFilenameFromUrl(cli.url));
        const actual = await sha256File(filePath);
        if (actual.sha256 !== cli.sha256.toLowerCase()) {
          throw new Error(`${label}: disk sha256 ${actual.sha256} != registry ${cli.sha256}`);
        }
        if (actual.size_bytes !== cli.size_bytes) {
          throw new Error(`${label}: disk size ${actual.size_bytes} != registry ${cli.size_bytes}`);
        }
      }
      verifiedClis += 1;
    }
  }

  console.log(
    `verified ${registryPath} (key_id=${expectedKeyId}, sequence=${index.sequence}, extensions=${index.extensions.length}, bundles=${verifiedBundles}, clis=${verifiedClis}${artifactsDir ? ', disk-hashes=ok' : ''})`,
  );
}

async function main() {
  const { subcommand, flags } = parseArgs(process.argv.slice(2));
  if (subcommand === 'keygen') {
    await runKeygen(flags);
  } else if (subcommand === 'pack') {
    await runPack(flags);
  } else if (subcommand === 'index') {
    await runIndex(flags);
  } else if (subcommand === 'verify') {
    await runVerify(flags);
  } else {
    console.error(
      'Usage:\n' +
        '  node scripts/build-extension-bundle.mjs keygen [--out-seed <file>] [--json]\n' +
        '  node scripts/build-extension-bundle.mjs pack --ext-dir <dir> --platform <os-arch> --target-dir <dir> --out-dir <dir> [--key-id <id> --signing-key <seed-or-pem>]\n' +
        '  node scripts/build-extension-bundle.mjs index --input-dir <dir> --out <registry.json> [--base-url <url>] [--checksums <SHA256SUMS>] [--sequence <N>] [--ttl-days <D>] [--key-id <id> --signing-key-env <VAR>]\n' +
        '  node scripts/build-extension-bundle.mjs verify --registry <registry.json> --key-id <id> --public-key <b64url> [--dir <release-files>] [--expected-extensions <N>]',
    );
    process.exit(1);
  }
}

const isMain =
  process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;

if (isMain) {
  main().catch((err) => {
    console.error(`build-extension-bundle: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  });
}
