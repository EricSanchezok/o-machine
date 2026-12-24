#!/bin/sh
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

# Rebuild the sandbox with Zig 0.14.1 and a local, unmodified crates.io archive.
set -eu
archive=${1:?pass the path to rquickjs-sys-0.15.0.crate}
test "$(zig version)" = 0.14.1
python3 - "$archive" <<'PY'
from hashlib import sha256
from pathlib import Path
import sys
if sha256(Path(sys.argv[1]).read_bytes()).hexdigest() != 'a0204d8d85764c3e52c58764a91cfcd962d4f3eeb7cba6f37f570e86d4c3a940':
    raise SystemExit("Unexpected rquickjs-sys archive")
PY
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
tar xf "$archive" -C "$build"
cd "$(dirname "$0")"
q="$build/rquickjs-sys-0.15.0/quickjs"
zig cc -target wasm32-wasi -mexec-model=reactor -Oz -flto -DNDEBUG \
    -D_WASI_EMULATED_PROCESS_CLOCKS -D_WASI_EMULATED_SIGNAL -fno-ident \
    -Wl,-z,stack-size=393216 -Wl,--max-memory=20971520 -Wl,--strip-all \
    -I"$q" -o "$build/guest.wasm" guest.c "$q/dtoa.c" "$q/libunicode.c" "$q/libregexp.c"
node - "$build/guest.wasm" <<'JS'
const fs = require('node:fs')
// Carry the notices inside every copy of the embedded interpreter.
function lengthBytes(n) {
    const bytes = []
    while (n >= 128) {
        bytes.push((n & 127) | 128)
        n >>>= 7
    }
    return Buffer.from([...bytes, n])
}
const name = Buffer.from('THIRD-PARTY-NOTICES')
const notices = Buffer.concat([lengthBytes(name.length), name, fs.readFileSync(name.toString())])
const guest = Buffer.concat([
    fs.readFileSync(process.argv[2]), Buffer.of(0), lengthBytes(notices.length), notices,
])
const moduleObject = new WebAssembly.Module(guest)
if (WebAssembly.Module.imports(moduleObject).length) throw new Error('Guest imports are forbidden')
fs.writeFileSync('quickjs.wasm.gz', require('node:zlib').gzipSync(guest, {level: 9}))
JS
