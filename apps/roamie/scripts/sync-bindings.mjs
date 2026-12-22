#!/usr/bin/env node
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { buildLibrary, generateBindings, withTemporaryDirectory, workspace } from "./native-tools.mjs";

const { values } = parseArgs({ options: {
  check: { type: "boolean" },
  "out-dir": { type: "string" },
} });
const destination = resolve(values["out-dir"] ?? join(workspace, "ffi", "bindings"));
const library = buildLibrary();

function sources(root) {
  return readdirSync(root, { recursive: true }).filter((file) => /\.(kt|swift|h|modulemap)$/.test(file));
}

withTemporaryDirectory((fresh) => {
  generateBindings(library, fresh);
  const files = new Set(sources(fresh));
  if (existsSync(destination)) {
    const unexpected = sources(destination).filter((file) => !files.has(file));
    if (unexpected.length) throw new Error("Unexpected binding files: " + unexpected.join(", "));
  }
  for (const file of files) {
    const input = join(fresh, file);
    const output = join(destination, file);
    if (values.check) {
      if (!existsSync(output) || !readFileSync(input).equals(readFileSync(output))) {
        throw new Error("Missing or stale native binding: " + file);
      }
    } else {
      mkdirSync(dirname(output), { recursive: true });
      copyFileSync(input, output);
    }
  }
  console.log((values.check ? "Verified " : "Generated ") + files.size + " native binding files in " + destination);
});
