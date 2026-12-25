// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise the mobile client, gateway and Speech daemon over their real transports.
//! Only the host configuration store and its reload timing are simulated.

mod dictation;
mod reading;
pub(super) mod scripted;
mod supervisor;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use gateway::{GatewayServer, ServerConfig};
use kernel::{CancelToken, gateway::ExtensionSupervisor};
use o_machine_roamie_core::{
    RoamieError, contract::voice::SpeechAvailability, runtime::SessionHandle,
};
use om_ext_speech::{SpeechService, SpeechState};
use proto::{
    ExtensionConfigView, ExtensionId, ExtensionManifest, ExtensionSummary, TokenPolicy,
    event::Source,
};
use sdk::{ClientConfig, CreatePairingRequest, ExtensionClient, OMachineClient};
use serde_json::json;

use super::{enroll, host, open, operator, wait_until};
use crate::{
    harness::{Loopback, TestResult},
    local_storage::layout,
};
use supervisor::Supervisor;

fn host_config(manifest: &ExtensionManifest, id: &ExtensionId) -> TestResult<Supervisor> {
    let summary: ExtensionSummary = serde_json::from_value(json!({
        "id": id, "package": "omachine/speech", "connected": true,
        "permissions": manifest.bind_permissions(id)?,
        "management": { "kind": "supervised", "enabled": true, "state": "running" }
    }))?;
    let mut config: ExtensionConfigView = serde_json::from_value(json!({
        "extension_id": id, "schema_version": 1, "revision": 7, "schema": manifest.config,
        "values": {
            "recognition_provider": "disabled",
            "synthesis_provider": "openai-compatible",
            "synthesis_model": "local",
            "synthesis_base_url": "http://127.0.0.1:8000/v1",
            "voices": ["First", "Second"]
        }
    }))?;
    config.effective_values = config
        .schema
        .evaluate(&config.values, &std::collections::BTreeSet::new())
        .effective_values;
    Ok(Supervisor {
        summary,
        config: Mutex::new(config),
    })
}

async fn wait_for_revision(session: &SessionHandle, revision: u64) -> TestResult {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if session
                .resolve_speech(None)
                .await
                .is_ok_and(|target| target.revision == revision)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn independent_capabilities_and_revision_checked_preferences() -> TestResult {
    let Loopback {
        listener,
        kernel,
        client,
        session,
        ..
    } = Loopback::new(None).await?;
    let admin = operator(&client, &session)?;
    let manifest: ExtensionManifest = toml::from_str(include_str!(
        "../../../../../../../extensions/speech/extension.toml"
    ))?;
    let id = ExtensionId::new("studio")?;
    let supervisor = Arc::new(host_config(&manifest, &id)?);
    let store: Arc<dyn ExtensionSupervisor> = supervisor.clone();
    kernel
        .gateway()
        .attach_extension_supervisor(Arc::downgrade(&store));
    let token = "speech-fixture";
    kernel.gateway().set_memory_token(
        token,
        TokenPolicy::extension(manifest.bind_permissions(&id)?),
    )?;
    let gateway = GatewayServer::new(kernel.clone(), ServerConfig::default());
    let driver = OMachineClient::new(ClientConfig::new(admin.active_endpoint(), token))?;
    let speech = Arc::new(
        SpeechService::new(Source::new(id.source_id(), "extension")).map_err(|e| e.message)?,
    );
    let service = ExtensionClient::connect(driver, speech.registration())
        .with_initial_config(store.config_self(&id).await?);
    let check = async {
        let root = tempfile::tempdir()?;
        let runtime = open(&layout(root.path())?, Arc::default(), host()).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;
        wait_for_revision(&session, 7).await?;
        let target = session.resolve_speech(None).await?;
        assert_eq!(target.namespace, "studio");
        assert_eq!(target.recognition, SpeechAvailability::Unavailable);
        assert_eq!(target.playback, SpeechAvailability::OnlineOnly);
        let directory = session.speech_directory(None).await?;
        let profile = directory.selected.ok_or("missing instance")?;
        assert_eq!(profile.saved_revision.as_deref(), Some("7"));
        assert_eq!(profile.saved_voice.as_deref(), Some("First"));
        assert_eq!(profile.synthesis_speed, Some(1.0));
        assert_eq!(profile.recognition_state, SpeechState::Disabled);
        assert!(!serde_json::to_string(&profile)?.contains("127.0.0.1"));
        let unknown = session.speech_directory(Some("other".into())).await?;
        assert!(unknown.selected.is_none());
        let error = session
            .change_shared_voice("studio".into(), 7, "Other".into(), None)
            .await
            .err();
        assert_eq!(error, Some(RoamieError::InvalidTransition.into()));

        // An implicit voice must stay implicit on a speed-only edit.
        let saved = session
            .change_shared_voice("studio".into(), 7, "First".into(), Some(1.25))
            .await?;
        assert_eq!(saved.saved_revision.as_deref(), Some("8"));
        assert_eq!(saved.saved_synthesis_speed, Some(1.25));
        assert_eq!(saved.revision, "7");
        assert!(!store.config_get(&id).await?.values.contains_key("voice"));
        for revision in [7, 8] {
            let error = session
                .change_shared_voice("studio".into(), revision, "Second".into(), None)
                .await
                .err();
            assert_eq!(error, Some(RoamieError::StaleOperation.into()));
        }
        assert!(
            kernel
                .gateway()
                .notify_extension_config_changed(&id.source_id(), 8)
        );
        wait_for_revision(&session, 8).await?;
        let saved = session
            .change_shared_voice("studio".into(), 8, "Second".into(), None)
            .await?;
        assert_eq!(saved.saved_voice.as_deref(), Some("Second"));
        assert_eq!(saved.saved_synthesis_speed, Some(1.25));
        assert_eq!(saved.saved_revision.as_deref(), Some("9"));
        assert!(
            kernel
                .gateway()
                .notify_extension_config_changed(&id.source_id(), 9)
        );
        wait_for_revision(&session, 9).await?;
        let profile = session
            .speech_directory(None)
            .await?
            .selected
            .ok_or("missing instance")?;
        assert_eq!(profile.voice, "Second");
        assert_eq!(profile.synthesis_speed, Some(1.25));

        verify_voice_only_preferences(&session, &supervisor).await
    };
    tokio::select! {
        result = gateway.serve_listener(listener) => { result?; Err("gateway stopped".into()) },
        () = service.run(speech, CancelToken::new()) => Err("Speech stopped".into()),
        result = tokio::time::timeout(Duration::from_secs(20), check) => result?,
    }
}

async fn verify_voice_only_preferences(
    session: &SessionHandle,
    supervisor: &Supervisor,
) -> TestResult {
    // A third-party service may expose speed for playback, but allow
    // operator changes only to the shared voice.
    supervisor
        .config
        .lock()
        .map_err(|_| "config lock")?
        .schema
        .fields
        .retain(|field| field.key != "synthesis_speed");
    let restricted = session
        .speech_directory(None)
        .await?
        .selected
        .ok_or("missing instance")?;
    assert_eq!(restricted.saved_revision.as_deref(), Some("9"));
    assert_eq!(restricted.synthesis_speed, None);
    assert_eq!(
        session
            .change_shared_voice(
                supervisor.summary.id.to_string(),
                9,
                "Second".into(),
                Some(1.0)
            )
            .await
            .err(),
        Some(RoamieError::InvalidTransition.into())
    );
    assert_eq!(
        supervisor
            .config_get(&supervisor.summary.id)
            .await?
            .revision,
        9
    );
    Ok(())
}
