#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// build-extension-bundle.mjs — zero-dependency O-Machine extension packager and
// static `registry.json` index generator.
//
// Subcommands:
//   pack  --ext-dir <dir> --platform <os-arch> --target-dir <dir> --out-dir <dir>
//   index --input-dir <dir> --out <registry.json> [--base-url <url>] [--checksums <SHA256SUMS>]

import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import {
  chmod,
  copyFile,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  stat,
  writeFile,
} from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';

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
    // Support trailing commas inside TOML string arrays.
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

    // Handle multi-line arrays (`key = [\n  "a",\n]`).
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
    'control_namespaces',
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

  let cliRel = null;
  let cliBinName = null;
  let cliSrcPath = null;
  if (runtime.cli_command) {
    cliRel = withExeSuffix(runtime.cli_command, isWindows);
    cliBinName = path.basename(cliRel);
    cliSrcPath = path.join(targetDir, cliBinName);
    await stat(cliSrcPath);
  }

  const stagedManifestText = isWindows
    ? rewriteWindowsManifestPaths(manifestRaw, runtime.command, runtime.cli_command)
    : manifestRaw;
  const manifestSha256 = sha256Bytes(Buffer.from(stagedManifestText, 'utf8'));

  await mkdir(outDir, { recursive: true });
  const stageDir = await mkdtemp(path.join(os.tmpdir(), `om-ext-pack-${ext.id}-`));

  try {
    await writeFile(path.join(stageDir, 'extension.toml'), stagedManifestText, 'utf8');
    await chmod(path.join(stageDir, 'extension.toml'), 0o644);

    const serverDest = path.join(stageDir, ...serverRel.split('/'));
    await mkdir(path.dirname(serverDest), { recursive: true });
    await copyFile(serverSrcPath, serverDest);
    await chmod(serverDest, 0o755);

    if (cliRel && cliSrcPath) {
      const cliDest = path.join(stageDir, ...cliRel.split('/'));
      await mkdir(path.dirname(cliDest), { recursive: true });
      await copyFile(cliSrcPath, cliDest);
      await chmod(cliDest, 0o755);
    }

    const archiveFilename = `om-ext-${ext.id}-${ext.version}-${platform}.tar.gz`;
    const archivePath = path.join(outDir, archiveFilename);
    const stageTopEntries = (await readdir(stageDir)).sort();

    const tarResult = spawnSync(
      'tar',
      ['-czf', archivePath, '-C', stageDir, ...stageTopEntries],
      {
        stdio: 'inherit',
        env: { ...process.env, COPYFILE_DISABLE: '1' },
      },
    );
    if (tarResult.error) {
      throw tarResult.error;
    }
    if (tarResult.status !== 0) {
      throw new Error(`tar failed with exit code ${tarResult.status}`);
    }

    const bundleDigest = await sha256File(archivePath);

    let cliArtifact = null;
    if (cliBinName && cliSrcPath) {
      const cliStem = cliBinName.replace(/\.exe$/i, '');
      const cliOutName = isWindows
        ? `${cliStem}-${ext.version}-${platform}.exe`
        : `${cliStem}-${ext.version}-${platform}`;
      const cliOutPath = path.join(outDir, cliOutName);
      await copyFile(cliSrcPath, cliOutPath);
      await chmod(cliOutPath, 0o755);
      const cliDigest = await sha256File(cliOutPath);
      cliArtifact = {
        filename: cliOutName,
        sha256: cliDigest.sha256,
        size_bytes: cliDigest.size_bytes,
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
  } finally {
    await rm(stageDir, { recursive: true, force: true });
  }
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

main().catch((err) => {
  console.error(`build-extension-bundle: ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
});
