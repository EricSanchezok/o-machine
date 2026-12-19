#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { readFileSync } from "node:fs";
import { delimiter, dirname, join } from "node:path";
import { buildLibrary, generateBindings, libraryName, run, withTemporaryDirectory } from "./native-tools.mjs";

// Only the test gateway supplies this single-use input, never a command-line argument.
const ticket = readFileSync(0);
if (!ticket.length) throw new Error("Run the native integration test from Cargo");
const library = buildLibrary();
const libraryDirectory = dirname(library);

withTemporaryDirectory((directory) => {
  generateBindings(library, directory);
  const host = { input: ticket, stdio: ["pipe", "inherit", "inherit"], timeout: 30_000 };
  if (process.argv[2] === "swift") {
    const binary = join(directory, "smoke");
    run("swiftc", ["-swift-version", "6", "-parse-as-library",
      "-module-cache-path", join(directory, "modules"),
      "-Xcc", "-fmodule-map-file=" + join(directory, libraryName + "FFI.modulemap"),
      join(directory, libraryName + ".swift"),
      "mobile/modules/roamie-core-bridge/ios/KeychainSecretVault.swift",
      "ffi/tests/native/Smoke.swift", "-L", libraryDirectory, "-l" + libraryName, "-o", binary]);
    run(binary, [], { ...host, env: { ...process.env, DYLD_LIBRARY_PATH: libraryDirectory } });
  } else if (process.argv[2] === "kotlin") {
    const jar = join(directory, "smoke.jar");
    const classpath = process.env.CLASSPATH;
    if (!classpath) throw new Error("Set CLASSPATH to the Kotlin compiler, standard library, coroutines and JNA");
    run("java", ["org.jetbrains.kotlin.cli.jvm.K2JVMCompiler", "-no-stdlib", "-no-reflect",
      "-classpath", classpath, "-d", jar, join(directory, "uniffi", libraryName, libraryName + ".kt"),
      "ffi/tests/native/Smoke.kt"]);
    run("java", ["-Djna.library.path=" + libraryDirectory, "-cp", jar + delimiter + classpath, "SmokeKt"], host);
  } else {
    throw new Error("Expected swift or kotlin");
  }
});
