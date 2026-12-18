// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Zero-plaintext end-to-end payload encryption (`X25519` + `XChaCha20-Poly1305`) ensuring
//! stateless Push Relays never observe message text or notification metadata.
