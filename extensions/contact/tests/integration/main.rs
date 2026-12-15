// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Loopback HTTP checks for the narrow Contact Gateway routes.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use gateway::{GatewayServer, ServerConfig};
use kernel::oracle::{InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::{CancelToken, Kernel, KernelConfig};
use storage::StorageBundle;
use tower::ServiceExt as _;

struct UnusedOracle;

#[async_trait]
impl Oracle for UnusedOracle {
    fn model(&self, _name: &str) -> Option<ModelSpec> {
        None
    }

    fn models(&self) -> Vec<ModelSpec> {
        Vec::new()
    }

    async fn infer(
        &self,
        _request: InferRequest<'_>,
        _blobs: &dyn BlobStore,
        _cancel: &CancelToken,
        _on_delta: &(dyn for<'delta> Fn(InferDelta<'delta>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        unreachable!("contact Gateway boundary tests do not invoke inference")
    }
}

fn start_gateway() -> (GatewayServer, axum::Router) {
    let kernel = Arc::new(Kernel::new(
        KernelConfig::default(),
        StorageBundle::in_memory().into_kernel_deps(Arc::new(UnusedOracle)),
    ));
    let server = GatewayServer::new(kernel, ServerConfig::default());
    let router = server.router();
    (server, router)
}

#[tokio::test]
async fn contact_routes_enforce_json_and_contact_scoped_authentication()
-> Result<(), Box<dyn std::error::Error>> {
    let (server, router) = start_gateway();

    let ingress = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/contact/inbox")
                .body(Body::from("{}"))?,
        )
        .await?;
    assert_eq!(ingress.status(), StatusCode::BAD_REQUEST);

    let redemption = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/contact/invitations/redeem")
                .header("content-type", "text/plain")
                .body(Body::from("{}"))?,
        )
        .await?;
    assert_eq!(redemption.status(), StatusCode::BAD_REQUEST);

    let client_route = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/contact/client")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"operation":"contacts.list","payload":null}"#,
                ))?,
        )
        .await?;
    assert_eq!(client_route.status(), StatusCode::UNAUTHORIZED);

    server.shutdown();
    Ok(())
}
