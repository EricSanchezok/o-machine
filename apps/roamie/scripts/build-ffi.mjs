#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { copyFileSync, existsSync, mkdirSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { resolveAndroidArchitectures } from "../mobile/plugins/android-architectures.cjs";
import android from "../mobile/plugins/android-build.json" with { type: "json" };
import {
  buildLibrary, capture, generateBindings, libraryName, readIosDeploymentTarget, run,
  withTemporaryDirectory, workspace,
} from "./native-tools.mjs";

const { positionals, values } = parseArgs({
  allowPositionals: true,
  options: { "out-dir": { type: "string" } },
});
const [platform = "host"] = positionals;
if (positionals.length > 1 || !["host", "ios", "android"].includes(platform)) {
  throw new Error("Expected host, ios or android");
}
const destination = resolve(values["out-dir"] ?? join(workspace, "target", "native", platform));
const androidArchitectures =
  platform === "android" ? resolveAndroidArchitectures(process.env) : [];

function buildApple(bindings, scratch) {
  const headers = join(scratch, "headers");
  mkdirSync(headers);
  const module = libraryName + "FFI";
  copyFileSync(join(bindings, module + ".h"), join(headers, module + ".h"));
  copyFileSync(join(bindings, module + ".modulemap"), join(headers, "module.modulemap"));
  // Align rustc and C/asm crates (aws-lc-sys, ring) to RoamieBindings.podspec's iOS minimum
  // rather than letting rustc default to iOS 10.0 while Xcode SDK compiles for the latest iOS.
  const deploymentTarget = process.env.IPHONEOS_DEPLOYMENT_TARGET || readIosDeploymentTarget();
  const buildOptions = { env: { ...process.env, IPHONEOS_DEPLOYMENT_TARGET: deploymentTarget } };
  const device = buildLibrary("aarch64-apple-ios", buildOptions);
  const simulator = join(scratch, "lib" + libraryName + ".a");
  const slices = ["aarch64-apple-ios-sim", "x86_64-apple-ios"].map((target) =>
    buildLibrary(target, buildOptions),
  );
  run("xcrun", ["lipo", "-create", ...slices, "-output", simulator]);
  const framework = join(destination, "RoamieCore.xcframework");
  if (existsSync(framework)) throw new Error("Use a fresh output directory for " + framework);
  run("xcodebuild", ["-create-xcframework", "-library", device, "-headers", headers,
    "-library", simulator, "-headers", headers, "-output", framework]);
  copyFileSync(join(workspace, "ffi", "RoamieBindings.podspec"), join(destination, "RoamieBindings.podspec"));
}

function buildAndroid() {
  const jni = join(destination, "jniLibs");
  rmSync(jni, { recursive: true, force: true });
  const targets = androidArchitectures.flatMap((abi) => ["-t", abi]);
  run("cargo", ["ndk", ...targets, "--platform", String(android.minSdkVersion), "-o", jni,
    "build", "--locked", "--release", "--lib", "-p", "o-machine-roamie-ffi"]);
  const metadata = JSON.parse(capture("cargo", ["metadata", "--locked", "--format-version", "1",
    "--filter-platform", "aarch64-linux-android"]));
  const components = metadata.packages.filter((item) => item.name === "rustls-platform-verifier-android");
  if (components.length !== 1) throw new Error("Expected one Android certificate verifier dependency");
  console.log("Required Android component: org.rustls:rustls-platform-verifier:" + components[0].version);
}

if (platform === "ios") run("xcrun", ["--sdk", "iphoneos", "--show-sdk-path"]);
if (platform === "android") run("cargo", ["ndk", "--version"]);

const host = buildLibrary();
const bindings = join(destination, "bindings");
generateBindings(host, bindings);
if (platform === "ios") withTemporaryDirectory((scratch) => buildApple(bindings, scratch));
if (platform === "android") buildAndroid();
if (platform === "host") console.log("Native library: " + host);
console.log("Native output: " + destination);
