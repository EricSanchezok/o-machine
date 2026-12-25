// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { createHash } from "node:crypto";
import { createReadStream, readFileSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { verifyAndroidPermissions } from "./android-permissions.mjs";
import { capture, libraryName, run, withTemporaryDirectory, workspace } from "./native-tools.mjs";
import { resolveAndroidArchitectures } from "../mobile/plugins/android-architectures.cjs";
import build from "../mobile/plugins/android-build.json" with { type: "json" };

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    debug: { type: "boolean" },
    abi: { type: "string" },
    "expected-cert-sha256": { type: "string" },
    "expected-providers": { type: "string" },
    "expected-relay-origin": { type: "string" },
  },
});
if (positionals.length > 1) {
  throw new Error(
    "Usage: node scripts/verify-android-apk.mjs [--debug] [--abi NAME] [--expected-cert-sha256 HEX] [--expected-providers CSV] [--expected-relay-origin URL] [APK]",
  );
}
const architectures = resolveAndroidArchitectures(process.env, values.abi);
const expectedCertSha256 =
  values["expected-cert-sha256"] ?? process.env.OMACHINE_ROAMIE_EXPECTED_CERT_SHA256;
const expectedProviders =
  values["expected-providers"] ?? process.env.OMACHINE_ROAMIE_EXPECTED_PROVIDERS;
const expectedRelayOrigin =
  values["expected-relay-origin"] ?? process.env.OMACHINE_ROAMIE_EXPECTED_RELAY_ORIGIN;
const variant = values.debug ? "debug" : "release";
const apk = positionals[0] ? resolve(positionals[0])
  : join(workspace, "mobile/android/app/build/outputs/apk", variant, `app-${variant}.apk`);
const sdk = process.env.ANDROID_HOME || process.env.ANDROID_SDK_ROOT;
if (!sdk) throw new Error("Set ANDROID_HOME to the Android SDK directory");
const sdkTools = join(sdk, "build-tools", build.buildToolsVersion);
const ndk = process.env.ANDROID_NDK_HOME || join(sdk, "ndk", build.ndkVersion);
const prebuilt = join(ndk, "toolchains/llvm/prebuilt");
const hosts = readdirSync(prebuilt, { withFileTypes: true }).filter((entry) => entry.isDirectory());
if (hosts.length !== 1) throw new Error("Expected one LLVM toolchain under " + prebuilt);
const llvm = join(prebuilt, hosts[0].name, "bin");

function checkRustLibrary(path, abi, scratch) {
  const source = join(workspace, "target/native/android/jniLibs", abi, "lib" + libraryName + ".so");
  const packaged = readFileSync(path);
  if (packaged.equals(readFileSync(source))) return;
  // AGP strips symbols from some variants. Compare bytes after the same NDK transformation.
  const stripped = join(scratch, "stripped.so");
  run(join(llvm, "llvm-strip"), ["--strip-unneeded", "-o", stripped, source]);
  if (!packaged.equals(readFileSync(stripped))) {
    throw new Error(`Stale or unexpected Rust library for ${abi}. Finish the native build before assembling the APK.`);
  }
}

// Android's two independent alignment checks cover ZIP offsets and ELF segments.
// https://developer.android.com/guide/practices/page-sizes
function checkLoadSegments(library) {
  const headers = capture(join(llvm, "llvm-readelf"), ["-lW", library]);
  const segments = headers.split("\n").filter((line) => /^\s*LOAD\s/.test(line));
  if (!segments.length || !segments.every((line) => Number(line.trim().split(/\s+/).at(-1)) >= 16384)) {
    throw new Error("Missing or misaligned ELF load segment in " + library);
  }
}

function checkManifest() {
  const manifest = capture(join(sdkTools, "aapt2"), ["dump", "badging", apk]);
  if (!manifest.startsWith("package: name='dev.omachine.roamie' ") ||
      /^application-debuggable\s*$/m.test(manifest) !== Boolean(values.debug)) {
    throw new Error(`Expected a Roamie ${variant} APK`);
  }
  const minimum = /^(?:minSdkVersion|sdkVersion):'(\d+)'/m.exec(manifest);
  if (Number(minimum?.[1]) !== build.minSdkVersion) {
    throw new Error("Expected Android API " + build.minSdkVersion + " as the minimum");
  }
  const catalog = join(workspace, "mobile/android/roamie-notifications/providers.json");
  const providers = JSON.parse(readFileSync(catalog, "utf8"));
  if (expectedProviders !== undefined) {
    const wanted = expectedProviders
      .split(",")
      .map((entry) => entry.trim())
      .filter(Boolean)
      .sort();
    const actual = [...providers].sort();
    if (JSON.stringify(actual) !== JSON.stringify(wanted)) {
      throw new Error(
        `Expected notification providers [${wanted.join(", ")}], got [${actual.join(", ")}]`,
      );
    }
  }
  if (expectedRelayOrigin !== undefined) {
    const distributionKt = readFileSync(
      join(workspace, "mobile/android/roamie-notifications/Distribution.kt"),
      "utf8",
    );
    if (!distributionKt.includes(JSON.stringify(expectedRelayOrigin))) {
      throw new Error(`Expected Distribution.kt to trust relay origin ${expectedRelayOrigin}`);
    }
  }
  const permissions = capture(join(sdkTools, "aapt2"), ["dump", "permissions", apk]);
  verifyAndroidPermissions(permissions, providers, Boolean(values.debug));
}

function normalizeFingerprint(raw) {
  const hex = raw.replace(/[^0-9a-fA-F]/g, "").toLowerCase();
  if (hex.length !== 64) {
    throw new Error(`Invalid SHA-256 certificate fingerprint: ${raw}`);
  }
  return hex;
}

function checkSignature() {
  const output = capture(join(sdkTools, "apksigner"), ["verify", "--print-certs", apk]);
  if (!expectedCertSha256) return;
  const expected = normalizeFingerprint(expectedCertSha256);
  const digests = [...output.matchAll(/certificate SHA-256 digest:\s*([0-9a-fA-F:]+)/g)].map(
    (match) => normalizeFingerprint(match[1]),
  );
  if (!digests.length || !digests.includes(expected)) {
    throw new Error(
      `APK signing certificate SHA-256 mismatch (expected ${expected}, got [${digests.join(", ")}])`,
    );
  }
  console.log(`Verified APK signing certificate SHA-256: ${expected}`);
}

// Expo generates these resources. Check the merged APK too, since a manifest
// change or resource shrinker can drop a variant that is present in source.
function checkArtwork() {
  const dump = capture(join(sdkTools, "aapt2"), ["dump", "resources", apk]);
  const resources = new Map();
  for (const block of dump.split(/^\s*resource 0x[0-9a-f]+ /m).slice(1)) {
    const [name, ...values] = block.split(/\r?\n/);
    resources.set(name, new Set(values.map((line) => line.trim().split(" ")[0])));
  }
  function requireVariants(name, qualifiers) {
    for (const qualifier of qualifiers) {
      if (!resources.get(name)?.has(`(${qualifier})`)) {
        throw new Error(`APK missing ${name} for ${qualifier || "default"}`);
      }
    }
  }
  const densities = ["mdpi", "hdpi", "xhdpi", "xxhdpi", "xxxhdpi"];
  requireVariants("mipmap/ic_launcher", [...densities, "anydpi"]);
  requireVariants("mipmap/ic_launcher_round", [...densities, "anydpi"]);
  requireVariants("mipmap/ic_launcher_foreground", densities);
  requireVariants("mipmap/ic_launcher_monochrome", densities);
  requireVariants("drawable/roamie_notification", densities);
  requireVariants("drawable/splashscreen_logo", densities.flatMap((dpi) => [dpi, "night-" + dpi]));
  requireVariants("color/iconBackground", ["", "night"]);
  requireVariants("color/splashscreen_background", ["", "night"]);
}

function checkContents(scratch) {
  const entries = capture("jar", ["tf", apk]).split(/\r?\n/);
  if (!values.debug && !entries.includes("assets/index.android.bundle")) {
    throw new Error("Release APK missing the embedded JavaScript bundle");
  }
  const libraries = entries.filter((name) => name.startsWith("lib/") && name.endsWith(".so"));
  for (const name of libraries) {
    const match = /^lib\/([\w-]+)\/([\w.+-]+\.so)$/.exec(name);
    if (!match || !architectures.includes(match[1])) throw new Error("Unexpected native entry " + name);
  }
  if (new Set(libraries).size !== libraries.length) throw new Error("Duplicate native library");
  for (const abi of architectures) {
    const name = `lib/${abi}/lib${libraryName}.so`;
    if (!libraries.includes(name)) throw new Error("Missing " + name);
  }
  // Only unpack validated native entries, never the rest of the application.
  run("jar", ["xf", apk, ...libraries], { cwd: scratch });
  for (const abi of architectures) {
    checkRustLibrary(join(scratch, "lib", abi, "lib" + libraryName + ".so"), abi, scratch);
  }
  for (const name of libraries) checkLoadSegments(join(scratch, name));
  console.log(`Verified ${libraries.length} libraries for ${architectures.join(", ")}`);
}

checkSignature();
run(join(sdkTools, "zipalign"), ["-c", "-P", "16", "4", apk]);
checkManifest();
checkArtwork();
withTemporaryDirectory(checkContents);
const digest = createHash("sha256");
for await (const part of createReadStream(apk)) digest.update(part);
console.log(digest.digest("hex") + "  " + apk);
