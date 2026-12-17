// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Official pure-Rust `LiveKit` backend wrapping `livekit-api` (`v0.12`, Apache-2.0, zero
//! `libwebrtc`, zero OpenSSL) behind [`super::RealtimeProvider`].
//!
//! Upstream safeguards enforced here:
//! - Explicit `rustls` `ring` crypto provider + `webpki-roots` shared across `LiveKitApi` and
//!   clock-skew `Date` probing (`3s` connect timeout, `8s` per-request timeout, cooperative
//!   `CancelToken` cancellation).
//! - Explicit `Some(bool)` on every `VideoGrants` permission field so `None` never inherits
//!   permissive `can_publish_data` defaults.
//! - Complete `ParticipantPermission` structs on every `UpdateParticipant` call.
//! - `RemoveParticipantOptions { revoke_token_ts }` on every eviction to invalidate prior JWTs.
//! - Idempotent `ServerErrorCode::NOT_FOUND` handling on `delete_room` and `remove_participant`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use livekit_api::access_token::{AccessToken, VideoGrants};
use livekit_api::services::room::{
    CreateRoomOptions, RemoveParticipantOptions, SendDataOptions, UpdateParticipantOptions,
};
use livekit_api::services::{LiveKitApi, ServerError, ServerErrorCode, ServiceError};
use livekit_protocol as lk_proto;
use sdk::CancelToken;
use zeroize::Zeroizing;

use super::{
    CreateRoomSpec, MintTokenSpec, MintedToken, ParticipantUpdateSpec, ProviderProbeResult,
    ProviderRoomInfo, RealtimeProvider, require_configured_fields,
};
use crate::config::RealtimeRuntimeConfig;
use crate::contract::{
    RealtimeDataDelivery, RealtimeDispatchSummary, RealtimeError, RealtimeLiveParticipant,
    RealtimeLiveTrack, RealtimeParticipantPermissions, RealtimeProviderKind, RealtimePublishSource,
    Result,
};

const LIVEKIT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const LIVEKIT_REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const LIVEKIT_CLOCK_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Production `LiveKit` provider backed by official pure-Rust [`LiveKitApi`].
pub(crate) struct LiveKitProvider {
    cluster_fingerprint: String,
    server_url: String,
    api_url: String,
    api_key: String,
    api_secret: Zeroizing<String>,
    http: reqwest::Client,
    api: LiveKitApi,
}

impl fmt::Debug for LiveKitProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveKitProvider")
            .field("cluster_fingerprint", &self.cluster_fingerprint)
            .field("server_url", &self.server_url)
            .field("api_url", &self.api_url)
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl LiveKitProvider {
    /// Builds a [`LiveKitProvider`] from validated [`RealtimeRuntimeConfig`].
    pub(crate) fn from_config(cfg: &RealtimeRuntimeConfig) -> Result<Self> {
        cfg.validate()?;
        let (server_url, api_url, api_key, api_secret) = require_configured_fields(cfg)?;
        let http = build_ring_http_client(&api_url)?;
        let api =
            LiveKitApi::with_api_key_and_client(&api_url, &api_key, &api_secret, http.clone())
                .with_request_timeout(LIVEKIT_REQUEST_TIMEOUT);

        Ok(Self {
            cluster_fingerprint: cfg.cluster_fingerprint(),
            server_url,
            api_url,
            api_key,
            api_secret: Zeroizing::new(api_secret),
            http,
            api,
        })
    }

    async fn probe_clock_skew_ms(&self, cancel: &CancelToken) -> Option<i64> {
        let fut = self
            .http
            .get(&self.api_url)
            .timeout(LIVEKIT_CLOCK_PROBE_TIMEOUT)
            .send();
        let resp = cancel.run_until_cancelled(fut).await?.ok()?;
        let date_header = resp.headers().get(reqwest::header::DATE)?.to_str().ok()?;
        let remote_time = httpdate::parse_http_date(date_header).ok()?;
        let remote_ms = system_time_to_unix_ms(remote_time)?;
        let local_ms = system_time_to_unix_ms(SystemTime::now())?;
        Some(local_ms.saturating_sub(remote_ms))
    }
}

#[async_trait]
impl RealtimeProvider for LiveKitProvider {
    fn provider_kind(&self) -> RealtimeProviderKind {
        RealtimeProviderKind::Livekit
    }

    fn cluster_fingerprint(&self) -> &str {
        &self.cluster_fingerprint
    }

    fn server_url(&self) -> &str {
        &self.server_url
    }

    fn api_url(&self) -> &str {
        &self.api_url
    }

    async fn probe(&self, cancel: &CancelToken) -> Result<ProviderProbeResult> {
        let start = Instant::now();
        let rooms = run_cancellable(cancel, self.api.room().list_rooms(Vec::new())).await?;
        let latency_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let clock_skew_ms = self.probe_clock_skew_ms(cancel).await;
        Ok(ProviderProbeResult {
            live_rooms: rooms.len(),
            latency_ms,
            clock_skew_ms,
        })
    }

    async fn create_room(
        &self,
        spec: &CreateRoomSpec,
        cancel: &CancelToken,
    ) -> Result<ProviderRoomInfo> {
        let options = CreateRoomOptions {
            empty_timeout: spec.empty_timeout_secs,
            departure_timeout: spec.departure_timeout_secs,
            max_participants: spec.max_participants,
            metadata: spec.metadata.clone(),
            ..Default::default()
        };

        let room = if spec.min_playout_delay_ms.is_some() || spec.max_playout_delay_ms.is_some() {
            let min_delay = spec.min_playout_delay_ms.unwrap_or(0);
            let max_delay = spec.max_playout_delay_ms.unwrap_or(min_delay);
            Box::pin(run_cancellable(
                cancel,
                self.api
                    .room()
                    .create_room_with_playout_delay(&spec.name, options, min_delay, max_delay),
            ))
            .await?
        } else {
            Box::pin(run_cancellable(
                cancel,
                self.api.room().create_room(&spec.name, options),
            ))
            .await?
        };

        Ok(map_room(room))
    }

    async fn list_rooms(
        &self,
        names: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<Vec<ProviderRoomInfo>> {
        let rooms = run_cancellable(cancel, self.api.room().list_rooms(names)).await?;
        Ok(rooms.into_iter().map(map_room).collect())
    }

    async fn delete_room(&self, room: &str, cancel: &CancelToken) -> Result<()> {
        match cancel
            .run_until_cancelled(self.api.room().delete_room(room))
            .await
        {
            None => Err(RealtimeError::Cancelled("delete_room cancelled".to_owned())),
            Some(Ok(())) => Ok(()),
            Some(Err(err)) if is_not_found(&err) => Ok(()),
            Some(Err(err)) => Err(map_service_error("delete_room", err)),
        }
    }

    async fn update_room_metadata(
        &self,
        room: &str,
        metadata: &str,
        cancel: &CancelToken,
    ) -> Result<()> {
        let _ =
            run_cancellable(cancel, self.api.room().update_room_metadata(room, metadata)).await?;
        Ok(())
    }

    async fn list_participants(
        &self,
        room: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<RealtimeLiveParticipant>> {
        match cancel
            .run_until_cancelled(self.api.room().list_participants(room))
            .await
        {
            None => Err(RealtimeError::Cancelled(
                "list_participants cancelled".to_owned(),
            )),
            Some(Ok(list)) => Ok(list.into_iter().map(map_participant).collect()),
            Some(Err(err)) if is_not_found(&err) => Ok(Vec::new()),
            Some(Err(err)) => Err(map_service_error("list_participants", err)),
        }
    }

    async fn update_participant(
        &self,
        room: &str,
        identity: &str,
        update: &ParticipantUpdateSpec,
        cancel: &CancelToken,
    ) -> Result<()> {
        let options = UpdateParticipantOptions {
            permission: Some(to_proto_permission(&update.permissions)),
            attributes: update
                .attributes
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            name: update.display_name.clone().unwrap_or_default(),
            ..Default::default()
        };
        let _ = run_cancellable(
            cancel,
            self.api.room().update_participant(room, identity, options),
        )
        .await?;
        Ok(())
    }

    async fn remove_participant(
        &self,
        room: &str,
        identity: &str,
        revoke_token_ts_ms: Option<i64>,
        cancel: &CancelToken,
    ) -> Result<()> {
        let outcome = if let Some(ts_ms) = revoke_token_ts_ms {
            // LiveKit `revoke_token_ts` compares against JWT `nbf` in Unix seconds (not milliseconds).
            // Add 1 second so a JWT minted in the same wall-clock second is strictly invalidated.
            let revoke_token_ts_secs = ts_ms.div_euclid(1_000).saturating_add(1);
            let options = RemoveParticipantOptions {
                revoke_token_ts: revoke_token_ts_secs,
            };
            cancel
                .run_until_cancelled(
                    self.api
                        .room()
                        .remove_participant_with_options(room, identity, options),
                )
                .await
        } else {
            cancel
                .run_until_cancelled(self.api.room().remove_participant(room, identity))
                .await
        };
        match outcome {
            None => Err(RealtimeError::Cancelled(
                "remove_participant cancelled".to_owned(),
            )),
            Some(Ok(())) => Ok(()),
            Some(Err(err)) if is_not_found(&err) => Ok(()),
            Some(Err(err)) => Err(map_service_error("remove_participant", err)),
        }
    }

    async fn mute_published_track(
        &self,
        room: &str,
        identity: &str,
        track_sid: &str,
        muted: bool,
        cancel: &CancelToken,
    ) -> Result<RealtimeLiveTrack> {
        if room.trim().is_empty() || identity.trim().is_empty() || track_sid.trim().is_empty() {
            return Err(RealtimeError::InvalidArgument(
                "room, participant_identity, and track_sid must be non-empty".to_owned(),
            ));
        }
        let info = run_cancellable(
            cancel,
            self.api
                .room()
                .mute_published_track(room, identity, track_sid, muted),
        )
        .await?;
        Ok(map_track(info))
    }

    async fn send_data(
        &self,
        room: &str,
        data: Vec<u8>,
        delivery: RealtimeDataDelivery,
        topic: Option<String>,
        destinations: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<()> {
        let kind = match delivery {
            RealtimeDataDelivery::Reliable => lk_proto::data_packet::Kind::Reliable,
            RealtimeDataDelivery::Lossy => lk_proto::data_packet::Kind::Lossy,
        };
        let options = SendDataOptions {
            kind,
            destination_identities: destinations,
            topic,
            ..Default::default()
        };
        run_cancellable(cancel, self.api.room().send_data(room, data, options)).await?;
        Ok(())
    }

    async fn create_dispatch(
        &self,
        room: &str,
        agent_name: &str,
        metadata: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<RealtimeDispatchSummary> {
        let req = lk_proto::CreateAgentDispatchRequest {
            agent_name: agent_name.to_owned(),
            room: room.to_owned(),
            metadata: metadata.unwrap_or_default().to_owned(),
            ..Default::default()
        };
        let dispatch =
            run_cancellable(cancel, self.api.agent_dispatch().create_dispatch(req)).await?;
        Ok(map_dispatch(dispatch))
    }

    async fn list_dispatches(
        &self,
        room: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<RealtimeDispatchSummary>> {
        let list = run_cancellable(cancel, self.api.agent_dispatch().list_dispatch(room)).await?;
        Ok(list.into_iter().map(map_dispatch).collect())
    }

    async fn delete_dispatch(
        &self,
        room: &str,
        dispatch_id: &str,
        cancel: &CancelToken,
    ) -> Result<RealtimeDispatchSummary> {
        let deleted = run_cancellable(
            cancel,
            self.api.agent_dispatch().delete_dispatch(dispatch_id, room),
        )
        .await?;
        Ok(map_dispatch(deleted))
    }

    fn mint_join_token(&self, spec: &MintTokenSpec, now_ms: i64) -> Result<MintedToken> {
        let grants = VideoGrants {
            room_join: true,
            room: spec.room.clone(),
            // Explicitly set every boolean (`Some(...)`) so `livekit-token` never falls back to
            // permissive `can_publish_data` / `can_publish` defaults.
            can_subscribe: Some(spec.permissions.can_subscribe),
            can_publish: Some(spec.permissions.can_publish),
            can_publish_data: Some(spec.permissions.can_publish_data),
            can_publish_sources: spec
                .permissions
                .allowed_sources
                .iter()
                .map(|src| src.as_livekit_str().to_owned())
                .collect(),
            can_update_own_metadata: Some(spec.permissions.can_update_own_metadata),
            hidden: spec.permissions.hidden,
            agent: spec.permissions.is_agent,
            ..Default::default()
        };

        let mut builder = AccessToken::with_api_key(&self.api_key, self.api_secret.as_str())
            .with_identity(&spec.participant_identity)
            .with_ttl(Duration::from_secs(spec.ttl_secs))
            .with_grants(grants)
            .with_attributes(spec.attributes.iter().map(|(k, v)| (k.clone(), v.clone())));

        if let Some(ref name) = spec.display_name {
            builder = builder.with_name(name);
        }
        if spec.permissions.is_agent {
            builder = builder.with_kind("agent");
        }

        let token = builder
            .to_jwt()
            .map_err(|err| RealtimeError::Provider(format!("sign LiveKit JWT failed: {err}")))?;
        let ttl_ms = i64::try_from(spec.ttl_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
        Ok(MintedToken {
            token,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
        })
    }
}

fn build_ring_http_client(api_url: &str) -> Result<reqwest::Client> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|err| RealtimeError::Provider(format!("configure rustls TLS versions failed: {err}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();

    let mut builder = reqwest::Client::builder()
        .connect_timeout(LIVEKIT_CONNECT_TIMEOUT)
        .tls_backend_preconfigured(tls);
    if is_loopback_url(api_url) {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|err| RealtimeError::Provider(format!("build LiveKit HTTP client failed: {err}")))
}

fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

async fn run_cancellable<T, F>(cancel: &CancelToken, fut: F) -> Result<T>
where
    F: std::future::Future<Output = std::result::Result<T, ServiceError>>,
{
    match cancel.run_until_cancelled(fut).await {
        None => Err(RealtimeError::Cancelled(
            "LiveKit API request cancelled".to_owned(),
        )),
        Some(Ok(val)) => Ok(val),
        Some(Err(err)) => Err(map_service_error("livekit_api", err)),
    }
}

fn is_not_found(err: &ServiceError) -> bool {
    matches!(
        err,
        ServiceError::Twirp(ServerError::Twirp(code)) if code.code == ServerErrorCode::NOT_FOUND
    )
}

fn map_service_error(op: &str, err: ServiceError) -> RealtimeError {
    match err {
        ServiceError::Twirp(ServerError::Twirp(code)) => match code.code.as_str() {
            ServerErrorCode::NOT_FOUND => RealtimeError::NotFound(format!("{op}: {}", code.msg)),
            ServerErrorCode::INVALID_ARGUMENT | ServerErrorCode::MALFORMED => {
                RealtimeError::InvalidArgument(format!("{op}: {}", code.msg))
            }
            ServerErrorCode::UNAUTHENTICATED | ServerErrorCode::PERMISSION_DENIED => {
                RealtimeError::Unauthorized(format!("{op}: {}", code.msg))
            }
            ServerErrorCode::ALREADY_EXISTS | ServerErrorCode::FAILED_PRECONDITION => {
                RealtimeError::Conflict(format!("{op}: {}", code.msg))
            }
            _ => RealtimeError::Provider(format!("{op}: {code}")),
        },
        other => RealtimeError::Provider(format!("{op}: {other}")),
    }
}

#[allow(deprecated)]
fn to_proto_permission(perms: &RealtimeParticipantPermissions) -> lk_proto::ParticipantPermission {
    lk_proto::ParticipantPermission {
        can_subscribe: perms.can_subscribe,
        can_publish: perms.can_publish,
        can_publish_data: perms.can_publish_data,
        can_publish_sources: perms
            .allowed_sources
            .iter()
            .map(|src| map_publish_source_to_proto(*src) as i32)
            .collect(),
        hidden: perms.hidden,
        can_update_metadata: perms.can_update_own_metadata,
        agent: perms.is_agent,
        ..Default::default()
    }
}

const fn map_publish_source_to_proto(source: RealtimePublishSource) -> lk_proto::TrackSource {
    match source {
        RealtimePublishSource::Camera => lk_proto::TrackSource::Camera,
        RealtimePublishSource::Microphone => lk_proto::TrackSource::Microphone,
        RealtimePublishSource::ScreenShare => lk_proto::TrackSource::ScreenShare,
        RealtimePublishSource::ScreenShareAudio => lk_proto::TrackSource::ScreenShareAudio,
    }
}

fn map_room(room: lk_proto::Room) -> ProviderRoomInfo {
    ProviderRoomInfo {
        sid: room.sid,
        name: room.name,
        metadata: room.metadata,
        num_participants: room.num_participants,
        creation_time: room.creation_time,
    }
}

fn map_participant(p: lk_proto::ParticipantInfo) -> RealtimeLiveParticipant {
    let state = lk_proto::participant_info::State::try_from(p.state)
        .map_or("unknown", |s| match s {
            lk_proto::participant_info::State::Joining => "joining",
            lk_proto::participant_info::State::Joined => "joined",
            lk_proto::participant_info::State::Active => "active",
            lk_proto::participant_info::State::Disconnected => "disconnected",
        })
        .to_owned();
    let kind = lk_proto::participant_info::Kind::try_from(p.kind)
        .map_or("standard", |k| match k {
            lk_proto::participant_info::Kind::Standard => "standard",
            lk_proto::participant_info::Kind::Ingress => "ingress",
            lk_proto::participant_info::Kind::Egress => "egress",
            lk_proto::participant_info::Kind::Sip => "sip",
            lk_proto::participant_info::Kind::Agent => "agent",
            lk_proto::participant_info::Kind::Connector => "connector",
            lk_proto::participant_info::Kind::Bridge => "bridge",
        })
        .to_owned();
    let attributes: BTreeMap<String, String> = p.attributes.into_iter().collect();
    let tracks = p.tracks.into_iter().map(map_track).collect();

    RealtimeLiveParticipant {
        sid: p.sid,
        identity: p.identity,
        name: p.name,
        state,
        kind,
        joined_at: p.joined_at,
        attributes,
        tracks,
    }
}

#[allow(deprecated)]
fn map_track(t: lk_proto::TrackInfo) -> RealtimeLiveTrack {
    let kind = lk_proto::TrackType::try_from(t.r#type)
        .map_or("unknown", |k| match k {
            lk_proto::TrackType::Audio => "audio",
            lk_proto::TrackType::Video => "video",
            lk_proto::TrackType::Data => "data",
        })
        .to_owned();
    let source = lk_proto::TrackSource::try_from(t.source)
        .map_or("unknown", |s| match s {
            lk_proto::TrackSource::Unknown => "unknown",
            lk_proto::TrackSource::Camera => "camera",
            lk_proto::TrackSource::Microphone => "microphone",
            lk_proto::TrackSource::ScreenShare => "screen_share",
            lk_proto::TrackSource::ScreenShareAudio => "screen_share_audio",
        })
        .to_owned();
    let mime_type = (!t.mime_type.is_empty()).then_some(t.mime_type);
    let width = (t.width > 0).then_some(t.width);
    let height = (t.height > 0).then_some(t.height);
    RealtimeLiveTrack {
        sid: t.sid,
        name: t.name,
        kind,
        source,
        mime_type,
        muted: t.muted,
        width,
        height,
        simulcast: t.simulcast,
    }
}

fn map_dispatch(d: lk_proto::AgentDispatch) -> RealtimeDispatchSummary {
    RealtimeDispatchSummary {
        dispatch_id: d.id,
        agent_name: d.agent_name,
        room: d.room,
        metadata: d.metadata,
    }
}

fn system_time_to_unix_ms(time: SystemTime) -> Option<i64> {
    let dur = time.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_millis()).ok()
}
