// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::relay::parse_origin;
use proto::ExtensionManifest;

#[test]
fn scoped_daemon_manifest_is_accepted() -> Result<(), Box<dyn std::error::Error>> {
    let manifest: ExtensionManifest = toml::from_str(include_str!("../../extension.toml"))?;
    manifest.validate()?;
    Ok(())
}

#[test]
fn relay_uses_only_canonical_origins_and_local_cleartext_tunnels() {
    assert_eq!(
        parse_origin("https://relay.example/").as_deref(),
        Some("https://relay.example")
    );
    assert!(parse_origin("http://127.0.0.1:4141").is_some());
    for value in [
        "http://192.168.1.2",
        "http://external.example",
        "http://localhost.example",
        "https://username@relay.example",
        "https://relay.example/more",
        "https://relay.example?to=elsewhere",
        "https://relay.example/..",
        "https://127.1",
        "file:///tmp",
        "https://host#",
        " https://host",
    ] {
        assert!(parse_origin(value).is_none());
    }
}
