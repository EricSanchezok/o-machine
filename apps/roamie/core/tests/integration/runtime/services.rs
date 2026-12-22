// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{enroll, host, open, operator, wait_until};
use crate::{
    bots_and_voice::OrdinaryReply,
    harness::{TestResult, run_gateway},
    local_storage::layout,
};
use o_machine_roamie_core::{
    RoamieError,
    runtime::{ModelSlot, RuntimeError, ServiceOperation},
};
use sdk::CreatePairingRequest;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn model_edits_leave_other_slots_intact_and_refuse_an_unlisted_model() -> TestResult {
    run_gateway(Some(Arc::new(OrdinaryReply)), |client, id| async move {
        let root = tempfile::tempdir()?;
        let runtime = open(&layout(root.path())?, Arc::default(), host()).await?;
        let admin = operator(&client, &id)?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        let initial = session.model_settings().await?;
        assert!(
            initial
                .choices
                .model_ids
                .iter()
                .any(|id| id == "test/foreground")
        );
        assert!(initial.bot_model.is_none());
        let invalid = session
            .change_model(
                ModelSlot::Default,
                Some(initial.default_model.clone()),
                Some("not-in-inventory".into()),
            )
            .await;
        assert_eq!(invalid.err(), Some(RoamieError::InvalidTransition.into()));
        let applied = session
            .change_model(ModelSlot::Bot, None, Some("test/foreground".into()))
            .await?;
        assert!(applied.confirmed);
        let observed = admin.config().get().await?;
        assert_eq!(observed.default_model, initial.default_model);
        assert_eq!(observed.bot_model.as_deref(), Some("test/foreground"));
        // A form that was opened before a write may not clear the other client's choice.
        let stale = session.change_model(ModelSlot::Bot, None, None).await?;
        assert!(!stale.confirmed);
        assert_eq!(stale.settings.bot_model, observed.bot_model);
        let cleared = session
            .change_model(ModelSlot::Bot, observed.bot_model, None)
            .await?;
        assert!(cleared.confirmed);
        assert_eq!(admin.config().get().await?.bot_model, None);
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let restricted = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        assert_eq!(
            restricted.model_settings().await.err(),
            Some(RuntimeError::PermissionDenied)
        );
        assert_eq!(
            restricted
                .service("todo".into(), ServiceOperation::ListTodos { cursor: None })
                .await
                .err(),
            Some(RuntimeError::PermissionDenied)
        );
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn device_service_denial_does_not_invalidate_machine_credentials() -> TestResult {
    use super::faults::{Reply, with_responses};
    use gateway::protocol::PATH_CONTROL;

    with_responses(async |connected| {
        let session = &connected.session;
        let instance = session.pairing_instance_id().await?;
        for operation in [
            ServiceOperation::ListDevices {},
            ServiceOperation::InspectDevice {
                body_id: "desk".into(),
            },
        ] {
            connected.next_reply(
                PATH_CONTROL,
                Reply::Control(json!({
                    "ok":true, "payload":{"services":[{
                        "namespace":"devices", "interface":"embodied@1.0",
                        "actions":[{"name":"session.list"}, {"name":"session.inspect"}]
                    }]}
                })),
            )?;
            connected.next_reply(
                PATH_CONTROL,
                Reply::Control(json!({
                    "ok":false, "payload":{"code":"unauthorized","message":"device access denied"}
                })),
            )?;
            let response = session.service("devices".into(), operation).await;
            assert_eq!(response.err(), Some(RuntimeError::PermissionDenied));
            assert_eq!(session.pairing_instance_id().await?, instance);
            session.model_settings().await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn no_arbitrary_control_actions_or_cross_service_namespace() -> TestResult {
    for value in [
        r#"{"kind":"list_tools","server":"one","args":["unsafe"]}"#,
        r#"{"kind":"list_devices","body_id":"other"}"#,
        r#"{"kind":"search_memory","query":"one","as_bot":"other"}"#,
        r#"{"kind":"config.patch"}"#,
        r#"{"kind":"set_job_paused","job_id":"x","updated_at_ms":2,"paused":true,"trigger":{}}"#,
    ] {
        assert!(serde_json::from_str::<ServiceOperation>(value).is_err());
    }
    super::faults::with_responses(async |connected| {
        let response = connected
            .session
            .service("config".into(), ServiceOperation::ListServers {})
            .await;
        assert_eq!(response.err(), Some(RoamieError::StaleOperation.into()));
        Ok(())
    })
    .await
}
