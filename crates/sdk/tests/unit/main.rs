// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `sdk` (`ext-daemon` and `ext-cli` feature-gated surfaces).

#[cfg(feature = "ext-daemon")]
#[test]
fn load_daemon_env_validates_id_source_binding_and_redacts_debug()
-> Result<(), Box<dyn std::error::Error>> {
    use std::collections::HashMap;

    use sdk::daemon::load_daemon_env_from;

    let mut vars = HashMap::from([
        ("OMACHINE_EXT_ENDPOINT", "http://127.0.0.1:8080"),
        ("OMACHINE_EXT_TOKEN", "ephemeral-secret-xyz"),
        ("OMACHINE_EXT_ID", "demo-ext"),
        ("OMACHINE_EXT_SOURCE_ID", "ext:demo-ext"),
        ("OMACHINE_EXT_DATA_DIR", "/tmp/ext-data"),
        ("OMACHINE_EXT_WORKSPACE_DIR", "/tmp/workspace"),
    ]);

    let loaded = load_daemon_env_from(|k| vars.get(k).map(|v| (*v).to_owned()))?;
    assert_eq!(loaded.extension_id.as_str(), "demo-ext");
    assert_eq!(loaded.source_id.as_str(), "ext:demo-ext");
    let dbg = format!("{loaded:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("ephemeral-secret-xyz"));

    // Mismatched OMACHINE_EXT_SOURCE_ID is rejected.
    vars.insert("OMACHINE_EXT_SOURCE_ID", "ext:other");
    assert!(load_daemon_env_from(|k| vars.get(k).map(|v| (*v).to_owned())).is_err());

    // Invalid ExtensionId is rejected.
    vars.insert("OMACHINE_EXT_ID", "bad_underscore");
    vars.remove("OMACHINE_EXT_SOURCE_ID");
    assert!(load_daemon_env_from(|k| vars.get(k).map(|v| (*v).to_owned())).is_err());
    Ok(())
}

#[cfg(feature = "ext-cli")]
#[test]
fn cli_target_redacts_token_and_builds_client() {
    use sdk::cli::ExtensionCliTarget;

    let target = ExtensionCliTarget {
        endpoints: vec![
            "http://127.0.0.1:8080".to_owned(),
            "https://node.example.com".to_owned(),
        ],
        token: Some("super-secret-cli-token".to_owned()),
        machine_id: None,
        extension_id: Some("workspace-gpu".to_owned()),
        json: false,
        allow_insecure_http: false,
    };
    assert_eq!(
        target.resolve_control_namespace(None, "workspace"),
        "workspace-gpu"
    );
    assert_eq!(
        target.resolve_control_namespace(Some("custom-ns"), "workspace"),
        "custom-ns"
    );
    let dbg = format!("{target:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("super-secret-cli-token"));
    let client = target
        .build_client()
        .unwrap_or_else(|e| panic!("expected valid multi-endpoint client: {e}"));
    assert_eq!(
        client.endpoints(),
        vec![
            "http://127.0.0.1:8080".to_owned(),
            "https://node.example.com".to_owned()
        ]
    );

    // Single comma-delimited entry also splits cleanly into failover endpoints.
    let comma_target = ExtensionCliTarget {
        endpoints: vec!["http://127.0.0.1:8081, https://backup.example.com".to_owned()],
        token: Some("tok".to_owned()),
        machine_id: None,
        extension_id: None,
        json: false,
        allow_insecure_http: false,
    };
    assert_eq!(
        comma_target.resolve_control_namespace(None, "workspace"),
        "workspace"
    );
    let comma_client = comma_target
        .build_client()
        .unwrap_or_else(|e| panic!("expected comma-separated endpoints parsed: {e}"));
    assert_eq!(comma_client.endpoints().len(), 2);

    // Non-loopback plaintext HTTP is rejected unless `allow_insecure_http = true`.
    let mut insecure_target = ExtensionCliTarget {
        endpoints: vec!["http://203.0.113.10:8080".to_owned()],
        token: Some("tok".to_owned()),
        machine_id: None,
        extension_id: None,
        json: false,
        allow_insecure_http: false,
    };
    assert!(insecure_target.build_client().is_err());
    insecure_target.allow_insecure_http = true;
    assert!(insecure_target.build_client().is_ok());

    let missing_tok = ExtensionCliTarget {
        endpoints: vec!["http://127.0.0.1:8080".to_owned()],
        token: None,
        machine_id: None,
        extension_id: None,
        json: false,
        allow_insecure_http: false,
    };
    assert!(missing_tok.build_client().is_err());
    assert!(ExtensionCliTarget::is_json_env_set_from(|k| {
        (k == "OMACHINE_JSON").then(|| "1".to_owned())
    }));
}

#[cfg(feature = "client")]
#[test]
fn registry_client_enforces_strict_total_semver_order() -> Result<(), Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;

    use proto::{
        ExtensionContractsSection, ExtensionPermissionsSection, ExtensionRegistryIndex, PackageId,
        REGISTRY_SCHEMA_VERSION, RegistryArtifact, RegistryExtensionEntry,
    };
    use sdk::RegistryClient;

    let dummy_sha = "a".repeat(64);
    let make_entry = |ver: &str| -> Result<RegistryExtensionEntry, Box<dyn std::error::Error>> {
        let mut bundles = BTreeMap::new();
        bundles.insert(
            "linux-x86_64".to_owned(),
            RegistryArtifact {
                url: format!("https://example.com/demo-{ver}.tar.gz"),
                sha256: dummy_sha.clone(),
                size_bytes: Some(128),
                manifest_sha256: None,
                key_id: None,
                signature: None,
            },
        );
        Ok(RegistryExtensionEntry {
            package: PackageId::new("omachine/demo")?,
            version: ver.to_owned(),
            name: Some("Demo".to_owned()),
            description: None,
            protocol: proto::wire::EXTENSION_PROTOCOL_VERSION.to_owned(),
            api_level: proto::wire::EXTENSION_API_LEVEL,
            required_features: std::collections::BTreeSet::new(),
            contracts: ExtensionContractsSection::default(),
            permissions: ExtensionPermissionsSection::default(),
            bundles,
            cli: BTreeMap::new(),
        })
    };

    let index = ExtensionRegistryIndex {
        schema_version: REGISTRY_SCHEMA_VERSION,
        sequence: 1,
        expires_at_ms: 0,
        updated_at: None,
        extensions: vec![
            make_entry("2.0")?,
            make_entry("10.0.0")?,
            make_entry("2.0.0")?,
            make_entry("1.0.0-alpha.2")?,
            make_entry("1.0.0-alpha.10")?,
            make_entry("1.0.0-alpha.beta")?,
            make_entry("1.0.0")?,
            make_entry("nightly")?,
        ],
        key_id: None,
        signature: None,
    };
    let sorted = RegistryClient::search(&index, None);
    let versions: Vec<&str> = sorted.iter().map(|e| e.version.as_str()).collect();
    assert_eq!(
        versions,
        vec![
            "10.0.0",
            "2.0.0",
            "1.0.0",
            "1.0.0-alpha.beta",
            "1.0.0-alpha.10",
            "1.0.0-alpha.2",
            "nightly",
            "2.0",
        ]
    );
    assert_eq!(
        RegistryClient::resolve_entry(&index, "demo")?.version,
        "10.0.0"
    );
    Ok(())
}

#[cfg(feature = "client")]
#[tokio::test]
async fn registry_client_blocks_remote_file_urls_and_http_downgrade_redirects()
-> Result<(), Box<dyn std::error::Error>> {
    use sdk::RegistryClient;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    let dummy_sha = "a".repeat(64);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let malicious_json = serde_json::json!({
        "schema_version": 2,
        "sequence": 1,
        "extensions": [{
            "package": "omachine/demo",
            "version": "0.1.0",
            "protocol": proto::wire::EXTENSION_PROTOCOL_VERSION,
            "api_level": proto::wire::EXTENSION_API_LEVEL,
            "permissions": {},
            "bundles": {
                "linux-x86_64": {
                    "url": "file:///etc/passwd",
                    "sha256": dummy_sha
                }
            }
        }]
    })
    .to_string();
    let srv_body = malicious_json.clone();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut req_buf = [0_u8; 1024];
            let n = sock.read(&mut req_buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            if req.starts_with("GET /redirect") {
                let resp = "HTTP/1.1 302 Found\r\nLocation: http://203.0.113.10/evil.json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
            } else {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    srv_body.len(),
                    srv_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        }
    });

    let client = RegistryClient::new();
    let file_err = client
        .fetch_index(&format!("http://{addr}/registry.json"))
        .await;
    assert!(
        matches!(file_err, Err(sdk::GatewayError::InvalidArgument(_))),
        "remote registry with file:// artifact must be rejected: {file_err:?}"
    );
    let redir_err = client.fetch_index(&format!("http://{addr}/redirect")).await;
    assert!(
        matches!(redir_err, Err(sdk::GatewayError::InsecureEndpoint(_))),
        "redirect to non-loopback plaintext HTTP must be blocked: {redir_err:?}"
    );
    let _ = server.await;
    Ok(())
}

#[tokio::test]
async fn registry_client_allows_presigned_https_query_urls_and_loopback_query_redirects()
-> Result<(), Box<dyn std::error::Error>> {
    use sdk::RegistryClient;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let body = serde_json::json!({
        "schema_version": 2,
        "sequence": 1,
        "extensions": [{
            "package": "omachine/todo",
            "version": "0.1.0",
            "protocol": "om-ext/1",
            "api_level": 1,
            "permissions": {},
            "bundles": {
                "linux-x86_64": {
                    "url": "https://release-assets.githubusercontent.com/asset?sp=r&sv=2018-11-09&sig=abc&jwt=eyJ0",
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "size_bytes": 100,
                    "manifest_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                }
            }
        }]
    })
    .to_string();

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut req = [0_u8; 1024];
            let n = sock.read(&mut req).await.unwrap_or(0);
            let req_str = String::from_utf8_lossy(&req[..n]);
            if req_str.starts_with("GET /latest ") {
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr}/registry.json?sig=presigned&jwt=abc\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            } else {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        }
    });

    let client = RegistryClient::new();
    let index = client.fetch_index(&format!("http://{addr}/latest")).await?;
    assert_eq!(index.extensions.len(), 1);
    assert!(
        index.extensions[0].bundles["linux-x86_64"]
            .url
            .contains("?sp=r&sv=2018-11-09"),
        "presigned HTTPS query artifact URL must be preserved"
    );
    let _ = server.await;
    Ok(())
}

#[cfg(feature = "client")]
#[test]
fn default_registry_url_matches_release_channel() {
    let url = sdk::DEFAULT_REGISTRY_URL;
    if env!("CARGO_PKG_VERSION_PRE").is_empty() {
        assert!(
            url.ends_with("/releases/latest/download/registry.json"),
            "stable builds must target /releases/latest/download/registry.json, got: {url}"
        );
    } else {
        let expected_suffix = format!(
            "/releases/download/v{}/registry.json",
            env!("CARGO_PKG_VERSION")
        );
        assert!(
            url.ends_with(&expected_suffix),
            "pre-release builds must target {expected_suffix}, got: {url}"
        );
    }
}
