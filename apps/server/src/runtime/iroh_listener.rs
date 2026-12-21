// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The host owns discovery, relay readiness, and the address it publishes for the QUIC listener.

use std::sync::Arc;
use std::time::Duration;

use gateway::{GatewayServer, IROH_ALPN, build_iroh_relay_mode, format_iroh_endpoint_uri};
use iroh::{Endpoint, Watcher as _, endpoint::presets};
use kernel::Kernel;
use proto::IrohRelayMode;
use proto::identity::IdentityProfilePatch;
use tokio::sync::watch;
use tracing::warn;

use crate::config::IrohSection;
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;

// Allow the initial relay selection probe to finish before falling back to a local ticket.
const ONLINE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub(crate) struct IrohListener {
    endpoint: Endpoint,
    pub(crate) relay_mode: IrohRelayMode,
    publish_discovery: bool,
}

impl IrohListener {
    pub(super) async fn bind(config: &IrohSection, keystore: &Keystore) -> Result<Option<Self>> {
        if !config.enabled {
            return Ok(None);
        }
        let relay_mode = build_iroh_relay_mode(config.relay_mode, &config.relay_urls)?;
        let key = keystore.load_or_init_iroh_key()?;
        let builder = if config.publish_discovery {
            Endpoint::builder(presets::N0)
        } else {
            Endpoint::builder(presets::Minimal)
        };
        let endpoint = builder
            .secret_key(iroh::SecretKey::from_bytes(&key))
            .alpns(vec![IROH_ALPN.to_vec()])
            .relay_mode(relay_mode)
            .bind()
            .await
            .map_err(|err| {
                ServerError::Config(format!("failed to bind Iroh QUIC endpoint: {err}"))
            })?;
        if config.relay_mode != IrohRelayMode::Disabled
            && tokio::time::timeout(ONLINE_WAIT_TIMEOUT, endpoint.online())
                .await
                .is_err()
        {
            warn!("Iroh is listening but no relay is connected yet");
        }
        Ok(Some(Self {
            endpoint,
            relay_mode: config.relay_mode,
            publish_discovery: config.publish_discovery,
        }))
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.endpoint.is_closed()
    }

    pub(crate) fn matches_key(&self, key: &[u8; 32]) -> bool {
        self.endpoint.id() == iroh::SecretKey::from_bytes(key).public()
    }

    /// A private endpoint ID alone supplies no route to a new device.
    pub(crate) fn pairing_uri(&self) -> gateway::Result<Option<String>> {
        if self.is_closed() {
            return Ok(None);
        }
        let relays: Vec<_> = self
            .endpoint
            .home_relay_status()
            .get()
            .iter()
            .filter(|relay| relay.is_connected())
            .map(|relay| relay.url().to_string())
            .collect();
        if relays.is_empty() && !self.publish_discovery {
            return Ok(None);
        }
        format_iroh_endpoint_uri(&self.endpoint.id(), &relays).map(Some)
    }

    pub(super) async fn serve(
        self,
        server: GatewayServer,
        kernel: Arc<Kernel>,
        published: watch::Sender<Option<String>>,
    ) -> gateway::Result<()> {
        let (result, ()) = tokio::join!(
            server.serve_iroh(self.endpoint.clone()),
            self.publish_changes(&kernel, server.shutdown_token(), published),
        );
        result
    }

    async fn publish_changes(
        &self,
        kernel: &Kernel,
        shutdown: gateway::CancelToken,
        published: watch::Sender<Option<String>>,
    ) {
        let mut relays = self.endpoint.home_relay_status();
        // Reconcile the current address before waiting for changes. The first relay may
        // have connected during storage and extension recovery.
        while !shutdown.is_cancelled() && !self.is_closed() {
            relays.update();
            let result = kernel
                .gateway()
                .update_identity_profile(IdentityProfilePatch::default())
                .await;
            let retry = match result {
                Ok(profile) => {
                    let address = profile
                        .profile
                        .endpoints
                        .into_iter()
                        .find(|ep| proto::is_iroh_endpoint(ep));
                    published.send_if_modified(|current| {
                        if *current == address {
                            return false;
                        }
                        *current = address;
                        true
                    });
                    false
                }
                Err(err) => {
                    warn!(error = %err, "failed to publish Iroh relay change, retrying");
                    true
                }
            };
            tokio::select! {
                biased;
                () = self.endpoint.closed() => break,
                () = shutdown.cancelled() => break,
                changed = relays.updated() => if changed.is_err() { break; },
                () = tokio::time::sleep(Duration::from_secs(2)), if retry => {}
            }
        }
    }
}
