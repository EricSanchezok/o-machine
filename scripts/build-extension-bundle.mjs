#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// build-extension-bundle.mjs — zero-dependency O-Machine extension packager and
// static `registry.json` index generator.
//
// Uses pure-Node deterministic POSIX ustar `.tar` + `node:zlib` gzip compression so
// archives are identical across Linux, macOS, and Windows (no external `tar` dialect bugs).
//
// Subcommands:
//   pack  --ext-dir <dir> --platform <os-arch> --target-dir <dir> --out-dir <dir>
//   index --input-dir <dir> --out <registry.json> [--base-url <url>] [--checksums <SHA256SUMS>]

import { createHash } from 'node:crypto';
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

const REGISTRY_SCHEMA_VERSION = 1;
const EXTENSION_MANIFEST_SCHEMA_VERSION = 1;
const EXTENSION_PROTOCOL_VERSION = 'om-ext/0-alpha';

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
  let inQuotes = false;
  let escaped = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (ch === '\\' && inQuotes) {
      escaped = true;
      continue;
    }
    if (ch === '"') {
      inQuotes = !inQuotes;
      continue;
    }
    if (ch === '#' && !inQuotes) {
      return line.slice(0, i);
    }
  }
  return line;
}

function parseTomlValue(raw) {
  const trimmed = raw.trim();
  if (trimmed.startsWith('"')) {
    return JSON.parse(trimmed);
  }
  if (trimmed.startsWith('[')) {
    const normalized = trimmed.replace(/,\s*\]$/, ']');
    const parsed = JSON.parse(normalized);
    if (!Array.isArray(parsed)) {
      throw new Error(`expected array value, got: ${raw}`);
    }
    return parsed;
  }
  if (/^-?\d+$/.test(trimmed)) {
    return Number.parseInt(trimmed, 10);
  }
  if (trimmed === 'true') return true;
  if (trimmed === 'false') return false;
  throw new Error(`unsupported TOML value: ${raw}`);
}

/**
 * Parses O-Machine's canonical `extension.toml` structure without external dependencies.
 */
export function parseExtensionManifestToml(source) {
  const doc = {};
  let section = null;
  const lines = source.replace(/\r\n/g, '\n').split('\n');

  for (let i = 0; i < lines.length; i += 1) {
    const line = stripTomlComment(lines[i]).trim();
    if (!line) continue;

    if (line.startsWith('[') && line.endsWith(']')) {
      section = line.slice(1, -1).trim();
      if (!doc[section]) doc[section] = {};
      continue;
    }

    const eq = line.indexOf('=');
    if (eq === -1) {
      throw new Error(`invalid TOML line ${i + 1}: ${line}`);
    }
    const key = line.slice(0, eq).trim();
    let rawVal = line.slice(eq + 1).trim();

    while (rawVal.startsWith('[') && !rawVal.endsWith(']')) {
      i += 1;
      if (i >= lines.length) {
        throw new Error(`unterminated TOML array for '${key}'`);
      }
      rawVal += ' ' + stripTomlComment(lines[i]).trim();
    }

    const val = parseTomlValue(rawVal);
    if (section === null) {
      doc[key] = val;
    } else {
      doc[section][key] = val;
    }
  }
  return doc;
}

function validatePlatformTarget(platform) {
  if (!/^[a-z0-9]+-[a-z0-9_]+$/.test(platform) || platform.length > 48) {
    throw new Error(
      `invalid --platform '${platform}' (expected canonical '<os>-<arch>', e.g. 'linux-x86_64')`,
    );
  }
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

  // Standard 1024-byte EOF trailer (two zero blocks).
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
    out = out.replace(
      `command = "${serverRel}"`,
      `command = "${serverRel}.exe"`,
    );
  }
  if (cliRel && !cliRel.toLowerCase().endsWith('.exe')) {
    out = out.replace(
      `cli_command = "${cliRel}"`,
      `cli_command = "${cliRel}.exe"`,
    );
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
    'signal_emit',
    'inference_models',
  ]) {
    if (Array.isArray(perms[field]) && perms[field].length > 0) {
      out[field] = [...new Set(perms[field])].sort();
    }
  }
  return out;
}

async function runPack(flags) {
  const extDir = path.resolve(requireFlag(flags, 'ext-dir'));
  const platform = requireFlag(flags, 'platform');
  const targetDir = path.resolve(requireFlag(flags, 'target-dir'));
  const outDir = path.resolve(requireFlag(flags, 'out-dir'));
  validatePlatformTarget(platform);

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
  if (!ext.id || !ext.version) {
    throw new Error(`${manifestPath}: missing [extension].id or [extension].version`);
  }
  const protocol = ext.protocol ?? EXTENSION_PROTOCOL_VERSION;
  if (protocol !== EXTENSION_PROTOCOL_VERSION) {
    throw new Error(
      `${manifestPath}: unsupported protocol '${protocol}' (expected '${EXTENSION_PROTOCOL_VERSION}')`,
    );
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

  const tarBytes = buildDeterministicUstarTar(tarEntries);
  const gzBytes = gzipSync(tarBytes, { level: 9 });

  await mkdir(outDir, { recursive: true });
  const archiveFilename = `om-ext-${ext.id}-${ext.version}-${platform}.tar.gz`;
  const archivePath = path.join(outDir, archiveFilename);
  await writeFile(archivePath, gzBytes);

  const bundleDigest = {
    sha256: sha256Bytes(gzBytes),
    size_bytes: gzBytes.length,
  };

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
    cliArtifact = {
      filename: cliOutName,
      sha256: sha256Bytes(cliBytes),
      size_bytes: cliBytes.length,
    };
  }

  const meta = {
    id: ext.id,
    version: ext.version,
    ...(ext.name ? { name: ext.name } : {}),
    ...(ext.description ? { description: ext.description } : {}),
    protocol,
    permissions: buildPermissionsObject(parsed.permissions),
    platform,
    bundle: {
      filename: archiveFilename,
      sha256: bundleDigest.sha256,
      size_bytes: bundleDigest.size_bytes,
      manifest_sha256: manifestSha256,
    },
    ...(cliArtifact ? { cli: cliArtifact } : {}),
  };

  const metaPath = path.join(outDir, `om-ext-${ext.id}-${ext.version}-${platform}.meta.json`);
  await writeFile(metaPath, `${JSON.stringify(meta, null, 2)}\n`, 'utf8');
  console.log(
    `packed ${archiveFilename} (${bundleDigest.size_bytes} bytes, sha256=${bundleDigest.sha256})`,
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

  const allFiles = await collectFilesRecursive(inputDir);
  const metaFiles = allFiles.filter((file) => file.endsWith('.meta.json')).sort();
  if (metaFiles.length === 0) {
    throw new Error(`no *.meta.json fragments found under '${inputDir}'`);
  }

  const byIdVersion = new Map();
  for (const metaFile of metaFiles) {
    const meta = JSON.parse(await readFile(metaFile, 'utf8'));
    const key = `${meta.id}@${meta.version}`;
    let entry = byIdVersion.get(key);
    if (!entry) {
      entry = {
        id: meta.id,
        version: meta.version,
        ...(meta.name ? { name: meta.name } : {}),
        ...(meta.description ? { description: meta.description } : {}),
        protocol: meta.protocol ?? EXTENSION_PROTOCOL_VERSION,
        permissions: meta.permissions ?? {},
        bundles: {},
        cli: {},
      };
      byIdVersion.set(key, entry);
    }

    if (entry.bundles[meta.platform]) {
      throw new Error(`duplicate bundle metadata for '${key}' platform '${meta.platform}'`);
    }
    entry.bundles[meta.platform] = {
      url: joinArtifactUrl(baseUrl, meta.bundle.filename),
      sha256: meta.bundle.sha256,
      size_bytes: meta.bundle.size_bytes,
      manifest_sha256: meta.bundle.manifest_sha256,
    };

    if (meta.cli) {
      entry.cli[meta.platform] = {
        url: joinArtifactUrl(baseUrl, meta.cli.filename),
        sha256: meta.cli.sha256,
        size_bytes: meta.cli.size_bytes,
      };
    }
  }

  const extensions = [...byIdVersion.values()]
    .sort((a, b) => a.id.localeCompare(b.id) || a.version.localeCompare(b.version))
    .map((entry) => {
      const sortedBundles = Object.fromEntries(
        Object.entries(entry.bundles).sort(([a], [b]) => a.localeCompare(b)),
      );
      const sortedCli = Object.fromEntries(
        Object.entries(entry.cli).sort(([a], [b]) => a.localeCompare(b)),
      );
      const clean = {
        id: entry.id,
        version: entry.version,
        ...(entry.name ? { name: entry.name } : {}),
        ...(entry.description ? { description: entry.description } : {}),
        protocol: entry.protocol,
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
    updated_at: new Date().toISOString(),
    extensions,
  };

  await mkdir(path.dirname(outPath), { recursive: true });
  await writeFile(outPath, `${JSON.stringify(index, null, 2)}\n`, 'utf8');
  console.log(`wrote ${outPath} (${extensions.length} extension entries)`);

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

async function main() {
  const { subcommand, flags } = parseArgs(process.argv.slice(2));
  if (subcommand === 'pack') {
    await runPack(flags);
  } else if (subcommand === 'index') {
    await runIndex(flags);
  } else {
    console.error(
      'Usage:\n' +
        '  node scripts/build-extension-bundle.mjs pack --ext-dir <dir> --platform <os-arch> --target-dir <dir> --out-dir <dir>\n' +
        '  node scripts/build-extension-bundle.mjs index --input-dir <dir> --out <registry.json> [--base-url <url>] [--checksums <SHA256SUMS>]',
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
