// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { createHash } from "node:crypto";
import { createReadStream, readFileSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { capture, libraryName, run, withTemporaryDirectory, workspace } from "./native-tools.mjs";
import build from "../mobile/plugins/android-build.json" with { type: "json" };

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: { debug: { type: "boolean" }, abi: { type: "string" } },
});
if (positionals.length > 1 || (values.abi && !build.architectures.includes(values.abi))) {
  throw new Error("Usage: node scripts/verify-android-apk.mjs [--debug] [--abi NAME] [APK]");
}
const variant = values.debug ? "debug" : "release";
const apk = positionals[0] ? resolve(positionals[0])
  : join(workspace, "mobile/android/app/build/outputs/apk", variant, `app-${variant}.apk`);
const architectures = values.abi ? [values.abi] : build.architectures;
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
  const requested = new Set(Array.from(
    manifest.matchAll(/^uses-permission(?:-sdk-\d+)?: name='([^']+)'/gm),
    (match) => match[1],
  ));
  for (const permission of build.permissions) {
    if (!requested.has(permission)) throw new Error("APK missing " + permission);
  }
  for (const permission of build.blockedPermissions) {
    // The Expo debug source set can retain developer overlays.
    if (values.debug && permission === "android.permission.SYSTEM_ALERT_WINDOW") continue;
    if (requested.has(permission)) throw new Error("Unexpected APK permission " + permission);
  }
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

run(join(sdkTools, "apksigner"), ["verify", apk]);
run(join(sdkTools, "zipalign"), ["-c", "-P", "16", "4", apk]);
checkManifest();
withTemporaryDirectory(checkContents);
const digest = createHash("sha256");
for await (const part of createReadStream(apk)) digest.update(part);
console.log(digest.digest("hex") + "  " + apk);
