#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// release-version.mjs — zero-dependency SemVer channel parser, workspace/extension
// lockstep validator, trust-root extractor, CHANGELOG generator, and CI self-check
// for O-Machine's multi-contributor release pipeline (ADR 0029).
//
// Subcommands:
//   parse <tag-or-version> [--github-output <file>] [--json]
//   check [--tag <vX.Y.Z[-pre]>] [--require-changelog]
//   extract-trust-root [--github-output <file>] [--json]
//   bump <version> [--date YYYY-MM-DD] [--skip-cargo-lock]
//   extract-notes <version> --out <file>
//   self-check

import { execFileSync } from 'node:child_process';
import {
  appendFile,
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  writeFile,
} from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, '..');
const REPO_URL = 'https://github.com/EricSanchezok/o-machine';

// Strict SemVer 2.0.0 without build metadata (`+...` is forbidden in release tags & OCI tags).
const SEMVER_RE =
  /^v?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?$/;

const PR_COMMIT_RE =
  /^(?<type>feat|fix|docs|chore|refactor|perf|test|ci|build|revert)(?:\((?<scope>[a-z0-9._/-]+)\))?(?<breaking>!)?: (?<subject>.+)$/;

function parseArgs(argv) {
  const [subcommand, ...rest] = argv;
  const positionals = [];
  const flags = {};
  for (let i = 0; i < rest.length; i += 1) {
    const token = rest[i];
    if (!token.startsWith('--')) {
      positionals.push(token);
      continue;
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
  return { subcommand, positionals, flags };
}

export function parseSemVer(raw) {
  if (typeof raw !== 'string' || !raw.trim()) {
    throw new Error('empty release version');
  }
  const trimmed = raw.trim();
  const match = SEMVER_RE.exec(trimmed);
  if (!match) {
    throw new Error(
      `invalid SemVer '${trimmed}' (expected vX.Y.Z or vX.Y.Z-prerelease without '+' metadata)`,
    );
  }
  const [, major, minor, patch, prerelease = ''] = match;
  const version = prerelease ? `${major}.${minor}.${patch}-${prerelease}` : `${major}.${minor}.${patch}`;
  const isPrerelease = prerelease.length > 0;
  return {
    version,
    tag: `v${version}`,
    major,
    minor,
    patch,
    prerelease,
    is_prerelease: isPrerelease,
    is_stable: !isPrerelease,
    docker_alias_tag: isPrerelease ? 'edge' : 'latest',
    workspace_slim_alias: isPrerelease ? 'edge-slim' : 'slim',
  };
}

async function writeGithubOutputs(filePath, pairs) {
  const lines = Object.entries(pairs).map(([k, v]) => `${k}=${String(v)}`);
  await appendFile(filePath, `${lines.join('\n')}\n`, 'utf8');
}

function readSectionVersion(tomlText, sectionHeader, fileLabel) {
  const lines = tomlText.split(/\r?\n/);
  let inSection = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith('[')) {
      inSection = trimmed === sectionHeader;
      continue;
    }
    if (!inSection) continue;
    const match = /^version\s*=\s*"([^"]+)"/.exec(trimmed);
    if (match) {
      return match[1];
    }
  }
  throw new Error(`${fileLabel}: missing 'version = "..."' under ${sectionHeader}`);
}

function replaceSectionVersion(tomlText, sectionHeader, nextVersion, fileLabel) {
  const eol = tomlText.includes('\r\n') ? '\r\n' : '\n';
  const lines = tomlText.split(/\r?\n/);
  let inSection = false;
  let replaced = false;
  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    if (trimmed.startsWith('[')) {
      inSection = trimmed === sectionHeader;
      continue;
    }
    if (!inSection) continue;
    if (/^version\s*=\s*"[^"]+"/.test(trimmed)) {
      lines[i] = lines[i].replace(/version\s*=\s*"[^"]+"/, `version = "${nextVersion}"`);
      replaced = true;
      break;
    }
  }
  if (!replaced) {
    throw new Error(`${fileLabel}: cannot update 'version = "..."' under ${sectionHeader}`);
  }
  return lines.join(eol);
}

async function readWorkspaceVersion(repoRoot) {
  const cargoPath = path.join(repoRoot, 'Cargo.toml');
  const raw = await readFile(cargoPath, 'utf8');
  return readSectionVersion(raw, '[workspace.package]', 'Cargo.toml');
}

async function listExtensionManifestPaths(repoRoot) {
  const extRoot = path.join(repoRoot, 'extensions');
  const entries = await readdir(extRoot, { withFileTypes: true });
  const manifests = [];
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    manifests.push(path.join(extRoot, entry.name, 'extension.toml'));
  }
  return manifests.sort();
}

async function readExtensionVersions(repoRoot) {
  const manifests = await listExtensionManifestPaths(repoRoot);
  const out = [];
  for (const manifestPath of manifests) {
    const rel = path.relative(repoRoot, manifestPath);
    const raw = await readFile(manifestPath, 'utf8');
    const version = readSectionVersion(raw, '[extension]', rel);
    out.push({ path: manifestPath, rel, version });
  }
  return out;
}

const CLAUDE_PLUGIN_MANIFEST = '.claude-plugin/plugin.json';
const CLAUDE_MARKETPLACE_MANIFEST = '.claude-plugin/marketplace.json';
const HOMIE_CARGO_TOML = 'apps/homie/Cargo.toml';
const HOMIE_CARGO_LOCK = 'apps/homie/Cargo.lock';
const HOMIE_TAURI_CONF = 'apps/homie/desktop/tauri.conf.json';
const HOMIE_WEB_PACKAGE = 'apps/homie/web/package.json';
const ROAMIE_CARGO_TOML = 'apps/roamie/Cargo.toml';
const ROAMIE_CARGO_LOCK = 'apps/roamie/Cargo.lock';
const ROAMIE_MOBILE_PACKAGE = 'apps/roamie/mobile/package.json';
const ROAMIE_MOBILE_PACKAGE_LOCK = 'apps/roamie/mobile/package-lock.json';
const ROAMIE_PODSPECS = [
  'apps/roamie/ffi/RoamieBindings.podspec',
  'apps/roamie/mobile/modules/roamie-core-bridge/ios/RoamieCoreBridge.podspec',
  'apps/roamie/mobile/modules/roamie-native-audio/ios/RoamieNativeAudio.podspec',
];
const ROAMIE_GRADLE_FILES = [
  'apps/roamie/mobile/modules/roamie-core-bridge/android/build.gradle',
  'apps/roamie/mobile/modules/roamie-native-audio/android/build.gradle',
  'apps/roamie/mobile/modules/roamie-native-notifications/android/build.gradle',
];

const PODSPEC_VERSION_RE = /^([ \t]*(?:s|spec)\.version\s*=\s*)(['"])([^'"]+)\2/m;
const GRADLE_VERSION_RE = /^([ \t]*version\s*=\s*)(['"])([^'"]+)\2/m;

async function readClaudePluginVersions(repoRoot) {
  const out = [];
  const pluginPath = path.join(repoRoot, CLAUDE_PLUGIN_MANIFEST);
  const pluginJson = JSON.parse(await readFile(pluginPath, 'utf8'));
  if (typeof pluginJson.version !== 'string' || !pluginJson.version.trim()) {
    throw new Error(`${CLAUDE_PLUGIN_MANIFEST}: missing string 'version' field`);
  }
  out.push({ rel: CLAUDE_PLUGIN_MANIFEST, version: pluginJson.version.trim() });

  const marketplacePath = path.join(repoRoot, CLAUDE_MARKETPLACE_MANIFEST);
  const marketplaceJson = JSON.parse(await readFile(marketplacePath, 'utf8'));
  if (!Array.isArray(marketplaceJson.plugins) || marketplaceJson.plugins.length === 0) {
    throw new Error(`${CLAUDE_MARKETPLACE_MANIFEST}: missing non-empty 'plugins' array`);
  }
  for (const entry of marketplaceJson.plugins) {
    if (typeof entry?.version !== 'string' || !entry.version.trim()) {
      throw new Error(
        `${CLAUDE_MARKETPLACE_MANIFEST}: plugin '${entry?.name ?? '<unnamed>'}' missing string 'version' field`,
      );
    }
    out.push({
      rel: `${CLAUDE_MARKETPLACE_MANIFEST}[${entry.name ?? 'plugin'}]`,
      version: entry.version.trim(),
    });
  }
  return out;
}

async function bumpClaudePluginVersions(repoRoot, nextVersion) {
  const pluginPath = path.join(repoRoot, CLAUDE_PLUGIN_MANIFEST);
  const pluginJson = JSON.parse(await readFile(pluginPath, 'utf8'));
  pluginJson.version = nextVersion;
  await writeFile(pluginPath, `${JSON.stringify(pluginJson, null, 2)}\n`, 'utf8');

  const marketplacePath = path.join(repoRoot, CLAUDE_MARKETPLACE_MANIFEST);
  const marketplaceJson = JSON.parse(await readFile(marketplacePath, 'utf8'));
  if (!Array.isArray(marketplaceJson.plugins) || marketplaceJson.plugins.length === 0) {
    throw new Error(`${CLAUDE_MARKETPLACE_MANIFEST}: missing non-empty 'plugins' array`);
  }
  for (const entry of marketplaceJson.plugins) {
    entry.version = nextVersion;
  }
  await writeFile(marketplacePath, `${JSON.stringify(marketplaceJson, null, 2)}\n`, 'utf8');
}

async function readHomieVersions(repoRoot) {
  const out = [];

  const cargoRaw = await readFile(path.join(repoRoot, HOMIE_CARGO_TOML), 'utf8');
  out.push({
    rel: HOMIE_CARGO_TOML,
    version: readSectionVersion(cargoRaw, '[workspace.package]', HOMIE_CARGO_TOML),
  });

  for (const rel of [HOMIE_TAURI_CONF, HOMIE_WEB_PACKAGE]) {
    const json = JSON.parse(await readFile(path.join(repoRoot, rel), 'utf8'));
    if (typeof json.version !== 'string' || !json.version.trim()) {
      throw new Error(`${rel}: missing string 'version' field`);
    }
    out.push({ rel, version: json.version.trim() });
  }

  return out;
}

async function bumpHomieVersions(repoRoot, nextVersion) {
  const cargoPath = path.join(repoRoot, HOMIE_CARGO_TOML);
  const cargoRaw = await readFile(cargoPath, 'utf8');
  const cargoUpdated = replaceSectionVersion(
    cargoRaw,
    '[workspace.package]',
    nextVersion,
    HOMIE_CARGO_TOML,
  );
  await writeFile(cargoPath, cargoUpdated, 'utf8');

  for (const rel of [HOMIE_TAURI_CONF, HOMIE_WEB_PACKAGE]) {
    const filePath = path.join(repoRoot, rel);
    const json = JSON.parse(await readFile(filePath, 'utf8'));
    json.version = nextVersion;
    await writeFile(filePath, `${JSON.stringify(json, null, 2)}\n`, 'utf8');
  }
}

function readPatternVersion(text, pattern, fileLabel, description) {
  const match = pattern.exec(text);
  if (!match) {
    throw new Error(`${fileLabel}: missing ${description}`);
  }
  return match[3].trim();
}

function replacePatternVersion(text, pattern, nextVersion, fileLabel, description) {
  if (!pattern.test(text)) {
    throw new Error(`${fileLabel}: cannot update ${description}`);
  }
  return text.replace(pattern, `$1$2${nextVersion}$2`);
}

async function readRoamieVersions(repoRoot) {
  const out = [];

  const cargoRaw = await readFile(path.join(repoRoot, ROAMIE_CARGO_TOML), 'utf8');
  out.push({
    rel: ROAMIE_CARGO_TOML,
    version: readSectionVersion(cargoRaw, '[workspace.package]', ROAMIE_CARGO_TOML),
  });

  const pkgJson = JSON.parse(await readFile(path.join(repoRoot, ROAMIE_MOBILE_PACKAGE), 'utf8'));
  if (typeof pkgJson.version !== 'string' || !pkgJson.version.trim()) {
    throw new Error(`${ROAMIE_MOBILE_PACKAGE}: missing string 'version' field`);
  }
  out.push({ rel: ROAMIE_MOBILE_PACKAGE, version: pkgJson.version.trim() });

  const lockJson = JSON.parse(
    await readFile(path.join(repoRoot, ROAMIE_MOBILE_PACKAGE_LOCK), 'utf8'),
  );
  if (typeof lockJson.version !== 'string' || !lockJson.version.trim()) {
    throw new Error(`${ROAMIE_MOBILE_PACKAGE_LOCK}: missing root string 'version' field`);
  }
  out.push({ rel: ROAMIE_MOBILE_PACKAGE_LOCK, version: lockJson.version.trim() });

  const rootPkg = lockJson.packages?.[''];
  if (typeof rootPkg?.version !== 'string' || !rootPkg.version.trim()) {
    throw new Error(`${ROAMIE_MOBILE_PACKAGE_LOCK}: missing packages[""].version string field`);
  }
  out.push({
    rel: `${ROAMIE_MOBILE_PACKAGE_LOCK}[packages[""]]`,
    version: rootPkg.version.trim(),
  });

  for (const rel of ROAMIE_PODSPECS) {
    const raw = await readFile(path.join(repoRoot, rel), 'utf8');
    out.push({
      rel,
      version: readPatternVersion(raw, PODSPEC_VERSION_RE, rel, "podspec version ('s.version' / 'spec.version')"),
    });
  }

  for (const rel of ROAMIE_GRADLE_FILES) {
    const raw = await readFile(path.join(repoRoot, rel), 'utf8');
    out.push({
      rel,
      version: readPatternVersion(raw, GRADLE_VERSION_RE, rel, "Gradle 'version = ...'"),
    });
  }

  return out;
}

async function bumpRoamieVersions(repoRoot, nextVersion) {
  const cargoPath = path.join(repoRoot, ROAMIE_CARGO_TOML);
  const cargoRaw = await readFile(cargoPath, 'utf8');
  const cargoUpdated = replaceSectionVersion(
    cargoRaw,
    '[workspace.package]',
    nextVersion,
    ROAMIE_CARGO_TOML,
  );
  await writeFile(cargoPath, cargoUpdated, 'utf8');

  const pkgPath = path.join(repoRoot, ROAMIE_MOBILE_PACKAGE);
  const pkgJson = JSON.parse(await readFile(pkgPath, 'utf8'));
  pkgJson.version = nextVersion;
  await writeFile(pkgPath, `${JSON.stringify(pkgJson, null, 2)}\n`, 'utf8');

  const lockPath = path.join(repoRoot, ROAMIE_MOBILE_PACKAGE_LOCK);
  const lockJson = JSON.parse(await readFile(lockPath, 'utf8'));
  lockJson.version = nextVersion;
  if (!lockJson.packages || typeof lockJson.packages[''] !== 'object' || lockJson.packages[''] === null) {
    throw new Error(`${ROAMIE_MOBILE_PACKAGE_LOCK}: missing packages[""] object`);
  }
  lockJson.packages[''].version = nextVersion;
  await writeFile(lockPath, `${JSON.stringify(lockJson, null, 2)}\n`, 'utf8');

  for (const rel of ROAMIE_PODSPECS) {
    const filePath = path.join(repoRoot, rel);
    const raw = await readFile(filePath, 'utf8');
    const updated = replacePatternVersion(
      raw,
      PODSPEC_VERSION_RE,
      nextVersion,
      rel,
      "podspec version ('s.version' / 'spec.version')",
    );
    await writeFile(filePath, updated, 'utf8');
  }

  for (const rel of ROAMIE_GRADLE_FILES) {
    const filePath = path.join(repoRoot, rel);
    const raw = await readFile(filePath, 'utf8');
    const updated = replacePatternVersion(
      raw,
      GRADLE_VERSION_RE,
      nextVersion,
      rel,
      "Gradle 'version = ...'",
    );
    await writeFile(filePath, updated, 'utf8');
  }
}

async function readCargoLockWorkspaceVersions(repoRoot, lockRel = 'Cargo.lock') {
  const lockPath = path.join(repoRoot, lockRel);
  const raw = await readFile(lockPath, 'utf8');
  const blocks = raw.split(/\r?\n\[\[package\]\]\r?\n/);
  const out = [];
  for (let i = 1; i < blocks.length; i += 1) {
    const block = blocks[i];
    if (/^source\s*=/m.test(block)) continue;
    const nameMatch = /^name\s*=\s*"([^"]+)"/m.exec(block);
    const verMatch = /^version\s*=\s*"([^"]+)"/m.exec(block);
    if (nameMatch && verMatch) {
      out.push({ name: nameMatch[1], version: verMatch[1] });
    }
  }
  return out;
}

async function extractTrustRoot(repoRoot) {
  const trustPath = path.join(repoRoot, 'crates/proto/src/extension/trust.rs');
  const raw = await readFile(trustPath, 'utf8');
  const keyIdMatch = /pub const OFFICIAL_RELEASE_KEY_ID:\s*&str\s*=\s*"([^"]+)";/.exec(raw);
  const pubKeyMatch = /pub const OFFICIAL_RELEASE_PUBLIC_KEY:\s*&str\s*=\s*"([^"]+)";/.exec(raw);
  if (!keyIdMatch || !pubKeyMatch) {
    throw new Error(
      'crates/proto/src/extension/trust.rs: failed to extract OFFICIAL_RELEASE_KEY_ID or OFFICIAL_RELEASE_PUBLIC_KEY',
    );
  }
  const keyId = keyIdMatch[1];
  const publicKey = pubKeyMatch[1];
  const pubBytes = Buffer.from(publicKey, 'base64url');
  if (pubBytes.length !== 32) {
    throw new Error(
      `OFFICIAL_RELEASE_PUBLIC_KEY '${publicKey}' decoded to ${pubBytes.length} bytes (expected 32)`,
    );
  }
  return { key_id: keyId, public_key: publicKey };
}

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function extractChangelogSection(changelogText, version) {
  const headingRe = new RegExp(`^## \\[(?:v)?${escapeRegExp(version)}\\](?:\\s+-\\s+.*)?$`, 'm');
  const match = headingRe.exec(changelogText);
  if (!match) {
    return null;
  }
  const afterHeading = changelogText.slice(match.index + match[0].length);
  const nextHeadingIdx = afterHeading.search(/\r?\n## \[/);
  const body = (nextHeadingIdx === -1 ? afterHeading : afterHeading.slice(0, nextHeadingIdx)).trim();
  return body;
}

function renderChangelogSection(version, dateStr, prevTag, commitLines) {
  const breaking = [];
  const features = [];
  const fixes = [];
  const other = [];

  for (const line of commitLines) {
    const tab = line.indexOf('\t');
    if (tab === -1) continue;
    const sha = line.slice(0, tab).trim();
    const subject = line.slice(tab + 1).trim();
    if (!subject || subject.startsWith('chore(release):')) continue;

    const shortSha = sha.slice(0, 7);
    const parsed = PR_COMMIT_RE.exec(subject);
    if (parsed?.groups) {
      const { type, scope, breaking: bang, subject: desc } = parsed.groups;
      const prefix = scope ? `**${scope}**: ` : '';
      const entry = `- ${prefix}${desc} (\`${shortSha}\`)`;
      if (bang) {
        breaking.push(entry);
      } else if (type === 'feat') {
        features.push(entry);
      } else if (type === 'fix') {
        fixes.push(entry);
      } else {
        other.push(entry);
      }
    } else {
      other.push(`- ${subject} (\`${shortSha}\`)`);
    }
  }

  const chunks = [`## [v${version}] - ${dateStr}`];
  if (breaking.length > 0) {
    chunks.push('', '### Breaking Changes', '', ...breaking);
  }
  if (features.length > 0) {
    chunks.push('', '### Features', '', ...features);
  }
  if (fixes.length > 0) {
    chunks.push('', '### Fixes', '', ...fixes);
  }
  if (other.length > 0) {
    chunks.push('', '### Other Changes', '', ...other);
  }
  if (breaking.length === 0 && features.length === 0 && fixes.length === 0 && other.length === 0) {
    chunks.push('', '- Maintenance release.');
  }
  if (prevTag) {
    chunks.push('', `**Full Changelog**: ${REPO_URL}/compare/${prevTag}...v${version}`);
  }
  return chunks.join('\n');
}

function gitPrevTag(repoRoot) {
  try {
    return execFileSync('git', ['describe', '--tags', '--abbrev=0', '--match', 'v*'], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    }).trim();
  } catch {
    return '';
  }
}

function gitCommitSubjectsSince(repoRoot, prevTag) {
  const range = prevTag ? `${prevTag}..HEAD` : 'HEAD';
  const raw = execFileSync('git', ['log', range, '--no-merges', '--format=%H%x09%s'], {
    cwd: repoRoot,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
  return raw ? raw.split(/\r?\n/) : [];
}

async function runParse(positionals, flags) {
  const raw = positionals[0];
  if (!raw) {
    throw new Error('parse requires <tag-or-version>');
  }
  const info = parseSemVer(raw);
  if (typeof flags['github-output'] === 'string' && flags['github-output'].trim()) {
    await writeGithubOutputs(flags['github-output'].trim(), info);
  }
  if (flags.json) {
    console.log(JSON.stringify(info, null, 2));
  } else {
    console.log(
      `parsed ${info.tag} (version=${info.version}, prerelease=${info.is_prerelease}, docker_alias=${info.docker_alias_tag})`,
    );
  }
}

async function runCheck(flags) {
  const workspaceVersion = await readWorkspaceVersion(REPO_ROOT);
  const parsedWorkspace = parseSemVer(workspaceVersion);
  const extensions = await readExtensionVersions(REPO_ROOT);
  if (extensions.length === 0) {
    throw new Error('no extensions/*/extension.toml manifests found');
  }

  // Pre-1.0 lockstep validation: every official extension matches `[workspace.package].version`.
  // Kept cleanly separated from `readWorkspaceVersion()` so Phase 3 independent extension
  // versioning only relaxes this loop without changing core release validation.
  for (const ext of extensions) {
    parseSemVer(ext.version);
    if (ext.version !== parsedWorkspace.version) {
      throw new Error(
        `version drift: ${ext.rel} has version '${ext.version}', expected workspace version '${parsedWorkspace.version}'`,
      );
    }
  }

  const pluginVersions = await readClaudePluginVersions(REPO_ROOT);
  for (const plugin of pluginVersions) {
    parseSemVer(plugin.version);
    if (plugin.version !== parsedWorkspace.version) {
      throw new Error(
        `version drift: ${plugin.rel} has version '${plugin.version}', expected workspace version '${parsedWorkspace.version}'`,
      );
    }
  }

  const homieVersions = await readHomieVersions(REPO_ROOT);
  for (const entry of homieVersions) {
    parseSemVer(entry.version);
    if (entry.version !== parsedWorkspace.version) {
      throw new Error(
        `version drift: ${entry.rel} has version '${entry.version}', expected workspace version '${parsedWorkspace.version}'`,
      );
    }
  }

  const roamieVersions = await readRoamieVersions(REPO_ROOT);
  for (const entry of roamieVersions) {
    parseSemVer(entry.version);
    if (entry.version !== parsedWorkspace.version) {
      throw new Error(
        `version drift: ${entry.rel} has version '${entry.version}', expected workspace version '${parsedWorkspace.version}'`,
      );
    }
  }

  const lockMembers = await readCargoLockWorkspaceVersions(REPO_ROOT, 'Cargo.lock');
  if (lockMembers.length === 0) {
    throw new Error('Cargo.lock contains zero workspace member entries');
  }
  for (const member of lockMembers) {
    if (member.version !== parsedWorkspace.version) {
      throw new Error(
        `Cargo.lock drift: workspace package '${member.name}' has version '${member.version}', expected '${parsedWorkspace.version}' (run 'cargo update --workspace')`,
      );
    }
  }

  const homieLockMembers = await readCargoLockWorkspaceVersions(REPO_ROOT, HOMIE_CARGO_LOCK);
  if (homieLockMembers.length === 0) {
    throw new Error(`${HOMIE_CARGO_LOCK} contains zero workspace member entries`);
  }
  for (const member of homieLockMembers) {
    if (member.version !== parsedWorkspace.version) {
      throw new Error(
        `${HOMIE_CARGO_LOCK} drift: local package '${member.name}' has version '${member.version}', expected '${parsedWorkspace.version}' (run 'cargo update --manifest-path apps/homie/Cargo.toml --workspace')`,
      );
    }
  }

  const roamieLockMembers = await readCargoLockWorkspaceVersions(REPO_ROOT, ROAMIE_CARGO_LOCK);
  if (roamieLockMembers.length === 0) {
    throw new Error(`${ROAMIE_CARGO_LOCK} contains zero workspace member entries`);
  }
  for (const member of roamieLockMembers) {
    if (member.version !== parsedWorkspace.version) {
      throw new Error(
        `${ROAMIE_CARGO_LOCK} drift: local package '${member.name}' has version '${member.version}', expected '${parsedWorkspace.version}' (run 'cargo update --manifest-path apps/roamie/Cargo.toml --workspace')`,
      );
    }
  }

  if (typeof flags.tag === 'string' && flags.tag.trim()) {
    const parsedTag = parseSemVer(flags.tag.trim());
    if (parsedTag.version !== parsedWorkspace.version) {
      throw new Error(
        `tag/workspace mismatch: tag '${parsedTag.tag}' expects Cargo.toml version '${parsedTag.version}', found '${parsedWorkspace.version}' (run prepare-release.yml first)`,
      );
    }
  }

  if (flags['require-changelog']) {
    const changelogPath = path.join(REPO_ROOT, 'CHANGELOG.md');
    const changelog = await readFile(changelogPath, 'utf8');
    const body = extractChangelogSection(changelog, parsedWorkspace.version);
    if (!body) {
      throw new Error(
        `CHANGELOG.md is missing a non-empty '## [v${parsedWorkspace.version}]' section`,
      );
    }
  }

  console.log(
    `release-version check OK (workspace=${parsedWorkspace.version}, extensions=${extensions.length}, homie=ok, roamie=ok${typeof flags.tag === 'string' ? `, tag=${flags.tag}` : ''})`,
  );
}

async function runExtractTrustRoot(flags) {
  const trust = await extractTrustRoot(REPO_ROOT);
  if (typeof flags['github-output'] === 'string' && flags['github-output'].trim()) {
    await writeGithubOutputs(flags['github-output'].trim(), trust);
  }
  if (flags.json) {
    console.log(JSON.stringify(trust, null, 2));
  } else {
    console.log(`key_id=${trust.key_id} public_key=${trust.public_key}`);
  }
}

async function runBump(positionals, flags) {
  const raw = positionals[0];
  if (!raw) {
    throw new Error('bump requires <version>');
  }
  const info = parseSemVer(raw);
  const dateStr =
    typeof flags.date === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(flags.date.trim())
      ? flags.date.trim()
      : new Date().toISOString().slice(0, 10);

  const cargoPath = path.join(REPO_ROOT, 'Cargo.toml');
  const cargoRaw = await readFile(cargoPath, 'utf8');
  const cargoUpdated = replaceSectionVersion(
    cargoRaw,
    '[workspace.package]',
    info.version,
    'Cargo.toml',
  );
  await writeFile(cargoPath, cargoUpdated, 'utf8');

  const manifests = await listExtensionManifestPaths(REPO_ROOT);
  for (const manifestPath of manifests) {
    const rel = path.relative(REPO_ROOT, manifestPath);
    const rawManifest = await readFile(manifestPath, 'utf8');
    const updated = replaceSectionVersion(rawManifest, '[extension]', info.version, rel);
    await writeFile(manifestPath, updated, 'utf8');
  }

  await bumpClaudePluginVersions(REPO_ROOT, info.version);
  await bumpHomieVersions(REPO_ROOT, info.version);
  await bumpRoamieVersions(REPO_ROOT, info.version);

  if (!flags['skip-cargo-lock']) {
    execFileSync('cargo', ['update', '--workspace'], {
      cwd: REPO_ROOT,
      stdio: ['ignore', 'inherit', 'inherit'],
    });
    execFileSync('cargo', ['update', '--manifest-path', HOMIE_CARGO_TOML, '--workspace'], {
      cwd: REPO_ROOT,
      stdio: ['ignore', 'inherit', 'inherit'],
    });
    execFileSync('cargo', ['update', '--manifest-path', ROAMIE_CARGO_TOML, '--workspace'], {
      cwd: REPO_ROOT,
      stdio: ['ignore', 'inherit', 'inherit'],
    });
  }

  const changelogPath = path.join(REPO_ROOT, 'CHANGELOG.md');
  const changelog = await readFile(changelogPath, 'utf8');
  if (extractChangelogSection(changelog, info.version) !== null) {
    throw new Error(`CHANGELOG.md already contains a section for v${info.version}`);
  }
  const unreleasedRe = /^## \[Unreleased\]\s*$/m;
  const match = unreleasedRe.exec(changelog);
  if (!match) {
    throw new Error('CHANGELOG.md must contain a `## [Unreleased]` heading');
  }
  const prevTag = gitPrevTag(REPO_ROOT);
  const commits = gitCommitSubjectsSince(REPO_ROOT, prevTag);
  const section = renderChangelogSection(info.version, dateStr, prevTag, commits);
  const insertPos = match.index + match[0].length;
  const updatedChangelog = `${changelog.slice(0, insertPos)}\n\n${section}${changelog.slice(insertPos)}`;
  await writeFile(changelogPath, updatedChangelog, 'utf8');

  console.log(
    `bumped workspace + ${manifests.length} extensions + .claude-plugin + apps/homie + apps/roamie + Cargo.lock + CHANGELOG.md -> v${info.version} (prev=${prevTag || 'none'})`,
  );
}

async function runExtractNotes(positionals, flags) {
  const raw = positionals[0];
  if (!raw) {
    throw new Error('extract-notes requires <version>');
  }
  const outPath = typeof flags.out === 'string' && flags.out.trim() ? path.resolve(flags.out.trim()) : null;
  if (!outPath) {
    throw new Error('extract-notes requires --out <file>');
  }
  const info = parseSemVer(raw);
  const changelog = await readFile(path.join(REPO_ROOT, 'CHANGELOG.md'), 'utf8');
  const body = extractChangelogSection(changelog, info.version);
  if (!body) {
    throw new Error(`CHANGELOG.md has no release notes section for v${info.version}`);
  }
  await mkdir(path.dirname(outPath), { recursive: true });
  await writeFile(outPath, `${body}\n`, 'utf8');
  console.log(`extracted release notes for v${info.version} -> ${outPath}`);
}

async function runSelfCheck() {
  // 1. Validate live repository version lockstep & built-in Ed25519 trust root.
  await runCheck({});
  const trust = await extractTrustRoot(REPO_ROOT);

  // 2. Assert SemVer channel classification invariants (stable vs prerelease).
  const stable = parseSemVer('v1.2.3');
  if (stable.is_prerelease || stable.docker_alias_tag !== 'latest' || stable.workspace_slim_alias !== 'slim') {
    throw new Error(`unexpected stable SemVer parse: ${JSON.stringify(stable)}`);
  }
  const pre = parseSemVer('v0.2.0-alpha.1');
  if (!pre.is_prerelease || pre.docker_alias_tag !== 'edge' || pre.workspace_slim_alias !== 'edge-slim') {
    throw new Error(`unexpected prerelease SemVer parse: ${JSON.stringify(pre)}`);
  }

  // 3. Round-trip test Roamie version manifest bump + build-extension-bundle.mjs
  //    (both CLI-bearing and daemon-only extensions) keygen -> pack -> index -> verify.
  const tmpDir = await mkdtemp(path.join(os.tmpdir(), 'om-release-selfcheck-'));
  try {
    const roamieTmp = path.join(tmpDir, 'roamie-repo');
    for (const rel of [
      ROAMIE_CARGO_TOML,
      ROAMIE_MOBILE_PACKAGE,
      ROAMIE_MOBILE_PACKAGE_LOCK,
      ...ROAMIE_PODSPECS,
      ...ROAMIE_GRADLE_FILES,
    ]) {
      const dst = path.join(roamieTmp, rel);
      await mkdir(path.dirname(dst), { recursive: true });
      await writeFile(dst, await readFile(path.join(REPO_ROOT, rel), 'utf8'), 'utf8');
    }
    await bumpRoamieVersions(roamieTmp, '9.9.9-selfcheck.1');
    const bumpedRoamie = await readRoamieVersions(roamieTmp);
    for (const entry of bumpedRoamie) {
      if (entry.version !== '9.9.9-selfcheck.1') {
        throw new Error(
          `roamie bump self-check failed: ${entry.rel} has '${entry.version}', expected '9.9.9-selfcheck.1'`,
        );
      }
    }

    const extDir = path.join(tmpDir, 'ext');
    const daemonOnlyExtDir = path.join(tmpDir, 'ext-daemon-only');
    const targetDir = path.join(tmpDir, 'target');
    const outDir = path.join(tmpDir, 'dist');
    await mkdir(extDir, { recursive: true });
    await mkdir(daemonOnlyExtDir, { recursive: true });
    await mkdir(targetDir, { recursive: true });
    await mkdir(outDir, { recursive: true });

    await writeFile(
      path.join(extDir, 'extension.toml'),
      [
        'schema_version = 2',
        '',
        '[extension]',
        'package = "omachine/selfcheck"',
        'version = "0.1.0-alpha.1"',
        'name = "Self Check"',
        'description = "Ephemeral signing self-check"',
        'protocol = "om-ext/1"',
        'api_level = 1',
        '',
        '[contracts]',
        'provides = ["selfcheck@1.0"]',
        '',
        '[runtime]',
        'command = "bin/oms-ext-selfcheck"',
        'args = []',
        'cli_command = "bin/om-selfcheck"',
        '',
        '[permissions]',
        'upcalls = ["control"]',
        'control_provide = ["$self"]',
        'syscalls = []',
        '',
      ].join('\n'),
      'utf8',
    );
    await writeFile(
      path.join(daemonOnlyExtDir, 'extension.toml'),
      [
        'schema_version = 2',
        '',
        '[extension]',
        'package = "omachine/selfcheck-daemon"',
        'version = "0.1.0-alpha.1"',
        'name = "Self Check Daemon Only"',
        'description = "Ephemeral signing self-check without companion CLI"',
        'protocol = "om-ext/1"',
        'api_level = 1',
        '',
        '[contracts]',
        'provides = ["selfcheck-daemon@1.0"]',
        '',
        '[runtime]',
        'command = "bin/oms-ext-selfcheck-daemon"',
        'args = []',
        '',
        '[permissions]',
        'upcalls = ["control"]',
        'control_provide = ["$self"]',
        'syscalls = []',
        '',
      ].join('\n'),
      'utf8',
    );
    await writeFile(path.join(targetDir, 'oms-ext-selfcheck'), '#!/bin/sh\necho ok\n', 'utf8');
    await writeFile(path.join(targetDir, 'om-selfcheck'), '#!/bin/sh\necho ok\n', 'utf8');
    await writeFile(path.join(targetDir, 'oms-ext-selfcheck-daemon'), '#!/bin/sh\necho ok\n', 'utf8');
    await chmod(path.join(targetDir, 'oms-ext-selfcheck'), 0o755);
    await chmod(path.join(targetDir, 'om-selfcheck'), 0o755);
    await chmod(path.join(targetDir, 'oms-ext-selfcheck-daemon'), 0o755);

    const bundler = path.join(REPO_ROOT, 'scripts/build-extension-bundle.mjs');
    const keyJson = JSON.parse(
      execFileSync(process.execPath, [bundler, 'keygen', '--json'], { encoding: 'utf8' }),
    );
    for (const dir of [extDir, daemonOnlyExtDir]) {
      execFileSync(
        process.execPath,
        [
          bundler,
          'pack',
          '--ext-dir',
          dir,
          '--platform',
          'linux-x86_64',
          '--target-dir',
          targetDir,
          '--out-dir',
          outDir,
        ],
        { stdio: 'pipe' },
      );
    }
    const registryPath = path.join(outDir, 'registry.json');
    execFileSync(
      process.execPath,
      [
        bundler,
        'index',
        '--input-dir',
        outDir,
        '--base-url',
        'https://example.invalid/releases/download/v0.1.0-alpha.1',
        '--out',
        registryPath,
        '--key-id',
        'selfcheck-v1',
        '--signing-key-env',
        'OMACHINE_SELFCHECK_KEY',
      ],
      {
        stdio: 'pipe',
        env: { ...process.env, OMACHINE_SELFCHECK_KEY: keyJson.secret_seed },
      },
    );
    execFileSync(
      process.execPath,
      [
        bundler,
        'verify',
        '--registry',
        registryPath,
        '--dir',
        outDir,
        '--key-id',
        'selfcheck-v1',
        '--public-key',
        keyJson.public_key,
        '--expected-extensions',
        '2',
      ],
      { stdio: 'pipe' },
    );
  } finally {
    await rm(tmpDir, { recursive: true, force: true });
  }

  console.log(
    `release-version self-check OK (trust_root=${trust.key_id}, roamie_bump=ok, bundle_sign_verify=ok)`,
  );
}

async function main() {
  const { subcommand, positionals, flags } = parseArgs(process.argv.slice(2));
  if (subcommand === 'parse') {
    await runParse(positionals, flags);
  } else if (subcommand === 'check') {
    await runCheck(flags);
  } else if (subcommand === 'extract-trust-root') {
    await runExtractTrustRoot(flags);
  } else if (subcommand === 'bump') {
    await runBump(positionals, flags);
  } else if (subcommand === 'extract-notes') {
    await runExtractNotes(positionals, flags);
  } else if (subcommand === 'self-check') {
    await runSelfCheck();
  } else {
    console.error(
      'Usage:\n' +
        '  node scripts/release-version.mjs parse <tag-or-version> [--github-output <file>] [--json]\n' +
        '  node scripts/release-version.mjs check [--tag <vX.Y.Z[-pre]>] [--require-changelog]\n' +
        '  node scripts/release-version.mjs extract-trust-root [--github-output <file>] [--json]\n' +
        '  node scripts/release-version.mjs bump <version> [--date YYYY-MM-DD] [--skip-cargo-lock]\n' +
        '  node scripts/release-version.mjs extract-notes <version> --out <file>\n' +
        '  node scripts/release-version.mjs self-check',
    );
    process.exit(1);
  }
}

const isMain =
  process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;
if (isMain) {
  main().catch((err) => {
    console.error(`release-version: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  });
}
