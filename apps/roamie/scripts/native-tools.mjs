// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export const workspace = fileURLToPath(new URL("../", import.meta.url));
export const libraryName = "o_machine_roamie_ffi";

export function readIosDeploymentTarget() {
  const podspecPath = join(workspace, "ffi", "RoamieBindings.podspec");
  const podspec = readFileSync(podspecPath, "utf8");
  const match = podspec.match(/spec\.platform\s*=\s*:ios,\s*['"]([^'"]+)['"]/);
  if (!match) {
    throw new Error("Missing iOS deployment target in " + podspecPath);
  }
  return match[1];
}

export function run(command, args, options = {}) {
  return execFileSync(command, args, { cwd: workspace, stdio: "inherit", ...options });
}

export function capture(command, args, options = {}) {
  return run(command, args, {
    stdio: ["ignore", "pipe", "inherit"],
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
    ...options,
  });
}

export function withTemporaryDirectory(operation) {
  const directory = mkdtempSync(join(tmpdir(), "roamie-native-"));
  try {
    return operation(directory);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

// Cargo reports the selected profile and target directory, including per-host overrides.
export function buildLibrary(target, options = {}) {
  const args = ["build", "--locked", "--lib", "-p", "o-machine-roamie-ffi",
    "--message-format=json-render-diagnostics"];
  if (target) args.push("--release", "--target", target);
  const output = capture("cargo", args, options);
  const suffix = target ? ".a" : { darwin: ".dylib", linux: ".so", win32: ".dll" }[process.platform];
  for (const line of output.trim().split("\n")) {
    const artifact = JSON.parse(line);
    if (artifact.reason !== "compiler-artifact" || artifact.target.name !== libraryName) continue;
    const path = artifact.filenames.find((file) => file.endsWith(suffix));
    if (path) return path;
  }
  throw new Error("Cargo did not produce the requested Roamie library");
}

export function generateBindings(library, output) {
  mkdirSync(output, { recursive: true });
  run("cargo", ["run", "--locked", "--quiet", "-p", "roamie-bindgen", "--",
    "generate", "--no-format", "--metadata-no-deps", "--language", "swift",
    "--language", "kotlin", "--out-dir", output, library]);
  const expected = [
    libraryName + ".swift",
    libraryName + "FFI.h",
    libraryName + "FFI.modulemap",
    join("uniffi", libraryName, libraryName + ".kt"),
  ];
  for (const file of expected) {
    const entry = statSync(join(output, file), { throwIfNoEntry: false });
    if (!entry?.isFile() || !entry.size) throw new Error("Missing or empty native binding: " + file);
  }
}
