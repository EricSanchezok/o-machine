// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Loopback HTTP checks for the narrow Contact Gateway routes.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use gateway::{GatewayServer, ServerConfig};
use kernel::gateway::{ControlContext, ControlNamespace};
use kernel::oracle::{InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle};
use kernel::store::BlobStore;
use kernel::{CancelToken, Kernel, KernelConfig, KernelError};
use proto::identity::{
    IdentityLog, IdentityProfile, IdentitySignature, IdentitySnapshot, KeyEvent, KeyEventKind,
    SignedIdentityProfile,
};
use proto::{
    ContactEnvelope, ContactGatewayIngress, ContactMessagePart, ContactUnsignedEnvelope, MachineId,
    SourceId, Value,
};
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

fn start_gateway() -> (GatewayServer, axum::Router, Arc<Kernel>) {
    let kernel = Arc::new(Kernel::new(
        KernelConfig::default(),
        StorageBundle::in_memory().into_kernel_deps(Arc::new(UnusedOracle)),
    ));
    let server = GatewayServer::new(Arc::clone(&kernel), ServerConfig::default());
    let router = server.router();
    (server, router, kernel)
}

#[tokio::test]
async fn contact_routes_enforce_json_and_contact_scoped_authentication()
-> Result<(), Box<dyn std::error::Error>> {
    let (server, router, _) = start_gateway();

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

struct DenyContactIngress;

#[async_trait]
impl ControlNamespace for DenyContactIngress {
    async fn handle(
        &self,
        action: &str,
        _payload: Value,
        _context: ControlContext,
    ) -> kernel::Result<Value> {
        assert_eq!(action, "gateway.receive");
        Err(KernelError::Unauthorized(
            "sender is blocked by local policy".to_owned(),
        ))
    }
}

#[tokio::test]
async fn contact_policy_denial_returns_non_retryable_forbidden()
-> Result<(), Box<dyn std::error::Error>> {
    let (server, router, kernel) = start_gateway();
    kernel
        .gateway()
        .register_control_service("contact", Arc::new(DenyContactIngress))?;
    let request = contact_ingress_request()?;
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/contact/inbox")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&request)?))?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response_body = to_bytes(response.into_body(), 16 * 1024).await?;
    let error: serde_json::Value = serde_json::from_slice(&response_body)?;
    assert_eq!(error.get("retryable"), Some(&serde_json::json!(false)));
    server.shutdown();
    Ok(())
}

fn contact_ingress_request() -> Result<ContactGatewayIngress, Box<dyn std::error::Error>> {
    let sender = MachineId::from_sha256_bytes(&[1_u8; 32]);
    let recipient = MachineId::from_sha256_bytes(&[2_u8; 32]);
    let source_id = SourceId::new("ext:contact")?;
    let identity = IdentitySnapshot {
        machine_id: sender.clone(),
        log: IdentityLog {
            machine_id: sender.clone(),
            events: vec![KeyEvent {
                seq: 0,
                created_at: 1,
                kind: KeyEventKind::Inception {
                    signing_key: "test-key".to_owned(),
                    next_key_hash: "test-next-key".to_owned(),
                },
                signature: "test-signature".to_owned(),
            }],
        },
        profile: SignedIdentityProfile {
            profile: IdentityProfile {
                machine_id: sender.clone(),
                version: 1,
                display_name: None,
                handle: None,
                endpoints: vec!["http://127.0.0.1:18000".to_owned()],
                updated_at: 1,
            },
            signature: "test-profile-signature".to_owned(),
        },
        proof: None,
    };
    Ok(ContactGatewayIngress {
        envelope: ContactEnvelope {
            message: ContactUnsignedEnvelope {
                version: 1,
                message_id: "cm_0000000000000001".to_owned(),
                sender_machine_id: sender.clone(),
                sender_profile_id: "codex".to_owned(),
                sender_source_id: source_id.clone(),
                recipient_machine_id: recipient,
                recipient_profile_id: None,
                created_at_ms: 1,
                expires_at_ms: 2,
                thread_id: "ct_0000000000000001".to_owned(),
                reply_to: None,
                parts: vec![ContactMessagePart::Text {
                    text: "policy test".to_owned(),
                }],
            },
            signature: IdentitySignature {
                machine_id: sender,
                key_seq: 0,
                source_id,
                purpose: "contact.message".to_owned(),
                payload_sha256: "test-payload-hash".to_owned(),
                signed_at: 1,
                signature: "test-message-signature".to_owned(),
            },
            sender_identity: identity,
        },
    })
}
