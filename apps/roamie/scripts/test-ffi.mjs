#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { readFileSync, writeFileSync } from "node:fs";
import { delimiter, dirname, join } from "node:path";
import { buildLibrary, generateBindings, libraryName, run } from "./native-tools.mjs";

// Cargo owns the scratch directory, child process group and deadline for each stage.
const [language, stage, directory] = process.argv.slice(2);
if (!directory || !["swift", "kotlin"].includes(language)) {
  throw new Error("Run the native integration test from Cargo");
}

const libraryPath = join(directory, "library-path");
const swiftBinary = join(directory, "smoke");
const kotlinJar = join(directory, "smoke.jar");

function classpath() {
  if (!process.env.CLASSPATH) {
    throw new Error("Set CLASSPATH to the Kotlin compiler, standard library, coroutines and JNA");
  }
  return process.env.CLASSPATH;
}

function compile(libraryDirectory) {
  if (language === "swift") {
    run("swiftc", ["-swift-version", "6", "-parse-as-library",
      "-module-cache-path", join(directory, "modules"),
      "-Xcc", "-fmodule-map-file=" + join(directory, libraryName + "FFI.modulemap"),
      join(directory, libraryName + ".swift"),
      "mobile/modules/roamie-core-bridge/ios/KeychainSecretVault.swift",
      "ffi/tests/native/Smoke.swift", "-L", libraryDirectory, "-l" + libraryName, "-o", swiftBinary]);
  } else {
    run("java", ["org.jetbrains.kotlin.cli.jvm.K2JVMCompiler", "-no-stdlib", "-no-reflect",
      "-classpath", classpath(), "-d", kotlinJar, join(directory, "uniffi", libraryName, libraryName + ".kt"),
      "mobile/modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/RoamieAndroid.kt",
      "mobile/modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/MediaTransfer.kt",
      "ffi/tests/native/android", "ffi/tests/native/Smoke.kt"]);
  }
}

// The host inherits the single-use ticket pipe directly. No copy in argv, files or Node.
function runHost(libraryDirectory) {
  if (language === "swift") {
    run(swiftBinary, [], { env: { ...process.env, TMPDIR: directory, DYLD_LIBRARY_PATH: libraryDirectory } });
  } else {
    run("java", ["-Djna.library.path=" + libraryDirectory, "-Djava.io.tmpdir=" + directory,
      "-cp", kotlinJar + delimiter + classpath(), "SmokeKt"]);
  }
}

switch (stage) {
  case "build":
    writeFileSync(libraryPath, buildLibrary());
    break;
  case "generate":
    generateBindings(readFileSync(libraryPath, "utf8"), directory);
    break;
  case "compile":
    compile(dirname(readFileSync(libraryPath, "utf8")));
    break;
  case "run":
    runHost(dirname(readFileSync(libraryPath, "utf8")));
    break;
  default:
    throw new Error("Unknown native test stage");
}
