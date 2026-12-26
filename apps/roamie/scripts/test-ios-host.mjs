#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { mkdirSync, readdirSync } from "node:fs";
import { arch } from "node:os";
import { dirname, join } from "node:path";
import { parseArgs } from "node:util";
import {
  buildLibrary, capture, generateBindings, libraryName, run, withTemporaryDirectory, workspace,
} from "./native-tools.mjs";

// The host suite uses real macOS audio conversion. The iOS API check uses the
// installed Mac Catalyst SDK and deliberately does not claim to build an IPA.
const { values } = parseArgs({
  options: { "pairing-stdin": { type: "string" } },
});
const live = values["pairing-stdin"];
if (live && (!["runtime", "voice"].includes(live) || process.stdin.isTTY)) {
  throw new Error("Pipe disposable pairing links and select runtime or voice");
}
if (process.platform !== "darwin") throw new Error("A Mac with Swift and the Apple SDK is required");

const core = "mobile/modules/roamie-core-bridge/ios";
const audio = "mobile/modules/roamie-native-audio/ios";
const tests = "mobile/tests/apple";
const swift = (directory) => readdirSync(join(workspace, directory), { recursive: true })
  .filter((file) => file.endsWith(".swift"))
  .sort()
  .map((file) => join(directory, file));
const runtime = swift(join(core, "Runtime"));
const voice = swift(join(core, "Voice"));
const strings = join(core, "System", "SystemStrings.swift");
const sharing = [...swift(join(core, "Sharing")), strings];
const media = [...swift(join(core, "Media")), ...sharing];
const presentation = swift(join(core, "Presentation"));
const hint = join(core, "System", "NotificationHint.swift");
const progress = join(core, "System", "ConversationProgress.swift");
const notifications = swift(join(core, "Notifications"));

withTemporaryDirectory((scratch) => {
  const artifact = buildLibrary();
  const library = dirname(artifact);
  const bindings = join(scratch, "bindings");
  generateBindings(artifact, bindings);
  const host = join(scratch, "host");
  const catalyst = join(scratch, "catalyst");
  mkdirSync(host);
  mkdirSync(catalyst);
  const base = ["-swift-version", "6", "-module-cache-path", join(scratch, "modules"),
    "-Xcc", "-fmodule-map-file=" + join(bindings, libraryName + "FFI.modulemap"), "-I", bindings];
  const generated = join(bindings, libraryName + ".swift");
  const flags = [...base, "-I", host, "-L", host, "-L", library,
    "-Xlinker", "-rpath", "-Xlinker", library];
  function compileModule(name, output, files, extra = []) {
    run("swiftc", [...flags, "-emit-module", "-emit-library", "-module-name", name,
      "-emit-module-path", join(host, name + ".swiftmodule"),
      "-o", join(host, "lib" + output + ".dylib"), ...extra, ...files]);
  }
  compileModule(libraryName, "Bindings", [generated], ["-l" + libraryName]);
  compileModule("RoamieNativeAudio", "RoamieNativeAudio",
    swift(audio).filter((file) => !/\/(VoiceDevice|AudioRoutes)\.swift$/.test(file)), ["-enable-testing"]);
  function probe(name, sources) {
    const output = join(host, name);
    run("swiftc", [...flags, "-parse-as-library", "-warnings-as-errors", "-lBindings", "-lRoamieNativeAudio",
      ...sources, join(tests, name + "Probe.swift"), "-o", output]);
    if (name !== "Voice" || live === "voice") {
      const liveRun = live === name.toLowerCase();
      const fixtures = name === "Audio" ? [join(workspace, "core/tests/fixtures/nihao.wav")] : [];
      run(output, liveRun ? ["--pairing-stdin"] : fixtures, {
        stdio: [liveRun ? "inherit" : "ignore", "inherit", "inherit"],
        env: { ...process.env, TMPDIR: scratch, DYLD_LIBRARY_PATH: [host, library].join(":") },
        timeout: 125_000,
      });
    }
  }
  probe("Language", [strings]);
  probe("Audio", ["CallPlayback", "CallDiagnostics", "InputFrames"].map((name) =>
    join(core, "Voice", name + ".swift")));
  probe("Location", [join(core, "System", "PhoneLocation.swift")]);
  probe("Media", [...runtime, ...media]);
  probe("Notification", [join(core, "Runtime", "HostFailure.swift"),
    join(core, "Notifications", "NotificationConsent.swift"), hint]);
  probe("Progress", [progress]);
  probe("Runtime", [...runtime, join(tests, "TestSupport.swift")]);
  probe("Voice", [...runtime, ...voice, join(tests, "TestSupport.swift")]);

  const sdk = capture("xcrun", ["--sdk", "macosx", "--show-sdk-path"]).trim();
  const support = join(sdk, "System/iOSSupport");
  const target = (arch() === "arm64" ? "arm64" : "x86_64") + "-apple-ios16.4-macabi";
  const ios = [...base, "-sdk", sdk, "-target", target, "-F", join(support, "System/Library/Frameworks"),
    "-I", join(support, "usr/include"), "-I", catalyst];
  function module(name, files) {
    run("swiftc", [...ios, "-emit-module", "-module-name", name,
      "-emit-module-path", join(catalyst, name + ".swiftmodule"), ...files]);
  }
  module(libraryName, [generated]);
  module("RoamieNativeAudio", swift(audio));
  run("swiftc", [...ios, "-typecheck", "-warnings-as-errors", "-module-name", "RoamieCoreBridge",
    ...runtime, ...voice, ...media, ...presentation, ...notifications, progress,
    join(core, "System", "ProgressCoordinator.swift"),
    hint, join(core, "System", "RoamieSystemEntry.swift"), join(core, "System", "DeviceLifecycle.swift"),
    join(core, "System", "PhoneLocation.swift"), join(core, "DeviceHost.swift"), join(core, "KeychainSecretVault.swift")]);
  run("swiftc", [...ios, "-typecheck", "-application-extension", "-warnings-as-errors",
    "-module-name", "RoamieNotification", strings, hint, ...swift("mobile/targets/ios/notification-service")]);
  run("swiftc", [...ios, "-typecheck", "-application-extension", "-warnings-as-errors",
    "-module-name", "RoamieShare", ...sharing, ...swift("mobile/targets/ios/share-extension")]);
  run("swiftc", [...ios, "-typecheck", "-application-extension", "-warnings-as-errors",
    "-module-name", "RoamieWidget", strings, progress, ...swift("mobile/targets/ios/live-activity-widget")]);
  console.log("Swift host and Mac Catalyst API checks passed");
});
