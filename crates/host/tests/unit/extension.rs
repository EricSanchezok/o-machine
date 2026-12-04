// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `host::extension` bundle packaging, extraction hardening, and atomic CLI install.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::Compression;
use flate2::write::GzEncoder;
use host::extension::{
    BundleLimits, extract_extension_bundle_tar_gz, extract_file_from_tar_gz,
    install_executable_atomic, pack_extension_bundle_tar_gz, read_manifest_from_tar_gz,
};

use crate::TestResult;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "omachine-host-ext-{label}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const VALID_MANIFEST_TOML: &str = r#"
schema_version = 1

[extension]
id = "demo"
version = "0.2.0"
name = "Demo Extension"
protocol = "om-ext/0-alpha"

[runtime]
command = "bin/oms-ext-demo"
cli_command = "bin/om-demo"

[permissions.upcalls]
capability = true
control = true
control_namespaces = ["demo"]

[permissions.syscalls]
storage = true
secrets = true
"#;

#[test]
fn pack_read_and_extract_extension_bundle_round_trip() -> TestResult {
    let src = TempDir::new("src")?;
    fs::create_dir_all(src.0.join("bin"))?;
    fs::write(src.0.join("extension.toml"), VALID_MANIFEST_TOML)?;
    fs::write(src.0.join("bin/oms-ext-demo"), b"#!/bin/sh\necho ext\n")?;
    fs::write(src.0.join("bin/om-demo"), b"#!/bin/sh\necho cli\n")?;

    let (packed_manifest, archive) = pack_extension_bundle_tar_gz(&src.0)?;
    assert_eq!(packed_manifest.extension.id, "demo");

    let inspected = read_manifest_from_tar_gz(&archive)?;
    assert_eq!(inspected, packed_manifest);

    let cli_bytes = extract_file_from_tar_gz(&archive, "bin/om-demo", 1024 * 1024)?;
    assert_eq!(cli_bytes, b"#!/bin/sh\necho cli\n");

    let dest = TempDir::new("dest")?;
    let extracted = extract_extension_bundle_tar_gz(&archive, &dest.0, BundleLimits::default())?;
    assert_eq!(extracted, packed_manifest);
    assert!(dest.0.join("bin/oms-ext-demo").is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(dest.0.join("bin/oms-ext-demo"))?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    let cli_dest = dest.0.join("installed/om-demo");
    install_executable_atomic(&cli_dest, &cli_bytes)?;
    assert_eq!(fs::read(&cli_dest)?, cli_bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&cli_dest)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
    Ok(())
}

#[test]
fn extract_rejects_traversal_symlinks_and_limits() -> TestResult {
    // 1. Hand-crafted Tar Slip archive (`../evil.txt`) bypassing tar::Builder's path check.
    let bad_traversal = build_raw_tar_gz(|builder| {
        let mut hdr = tar::Header::new_gnu();
        hdr.as_mut_bytes()[..11].copy_from_slice(b"../evil.txt");
        hdr.set_size(4);
        hdr.set_mode(0o644);
        hdr.set_cksum();
        builder.append(&hdr, &b"boom"[..])?;
        Ok(())
    })?;
    let dest = TempDir::new("reject-traversal")?;
    assert!(
        extract_extension_bundle_tar_gz(&bad_traversal, &dest.0, BundleLimits::default()).is_err()
    );

    // 2. Symlink entry archive
    let bad_symlink = build_raw_tar_gz(|builder| {
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Symlink);
        hdr.set_size(0);
        hdr.set_mode(0o777);
        builder.append_link(&mut hdr, "bin/link", "/etc/passwd")?;
        Ok(())
    })?;
    let dest_sym = TempDir::new("reject-symlink")?;
    assert!(
        extract_extension_bundle_tar_gz(&bad_symlink, &dest_sym.0, BundleLimits::default())
            .is_err()
    );

    // 3. Uncompressed byte limit enforced
    let src = TempDir::new("limit-src")?;
    fs::create_dir_all(src.0.join("bin"))?;
    fs::write(src.0.join("extension.toml"), VALID_MANIFEST_TOML)?;
    fs::write(src.0.join("bin/oms-ext-demo"), vec![b'A'; 4096])?;
    fs::write(src.0.join("bin/om-demo"), b"x")?;
    let (_, archive) = pack_extension_bundle_tar_gz(&src.0)?;

    let dest_lim = TempDir::new("reject-limit")?;
    let tiny_limits = BundleLimits {
        max_uncompressed_bytes: 512,
        max_entries: 64,
    };
    assert!(extract_extension_bundle_tar_gz(&archive, &dest_lim.0, tiny_limits).is_err());

    let entry_limits = BundleLimits {
        max_uncompressed_bytes: 1024 * 1024,
        max_entries: 1,
    };
    assert!(extract_extension_bundle_tar_gz(&archive, &dest_lim.0, entry_limits).is_err());

    // 4. Packing refuses symlinks in source directory
    #[cfg(unix)]
    {
        let sym_src = TempDir::new("pack-symlink")?;
        fs::create_dir_all(sym_src.0.join("bin"))?;
        fs::write(sym_src.0.join("extension.toml"), VALID_MANIFEST_TOML)?;
        fs::write(sym_src.0.join("bin/oms-ext-demo"), b"x")?;
        fs::write(sym_src.0.join("bin/om-demo"), b"x")?;
        std::os::unix::fs::symlink("/etc/hosts", sym_src.0.join("escape"))?;
        assert!(pack_extension_bundle_tar_gz(&sym_src.0).is_err());
    }

    Ok(())
}

fn build_raw_tar_gz(
    populate: impl FnOnce(&mut tar::Builder<GzEncoder<Vec<u8>>>) -> std::io::Result<()>,
) -> std::io::Result<Vec<u8>> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    populate(&mut builder)?;
    let encoder = builder.into_inner()?;
    encoder.finish()
}
