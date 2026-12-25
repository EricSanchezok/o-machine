// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One foreground phone, one active pairing and at most one outstanding watch.
//! No native permission query or sample until an official service is present.
use super::{
    MobilePlatform, RoamieRuntime, RuntimeError, RuntimeResult, RuntimeStatus, SessionHandle,
    control::RequestClass,
    extension::{self, SupervisedProvider},
};
use crate::contract::{lifecycle::ApplicationState, machine::SessionId};
use om_ext_location::contract::{
    self, LocationFix, LocationOutcome, LocationPermission, LocationPlatform, LocationResolution,
    LocationWatchAssignment, LocationWatchRequest,
};
use sdk::OMachineClient;
use sha2::{Digest, Sha256};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{Instant, sleep, sleep_until, timeout},
};

const REFRESH_INTERVAL: Duration = Duration::from_mins(2);
const COARSE_RETRY_COOLDOWN: Duration = Duration::from_secs(15);
const SENSOR_TIMEOUT: Duration = Duration::from_secs(16);
const UNINSTALLED_BACKOFF: Duration = Duration::from_secs(60);
const INITIAL_ERROR_BACKOFF: Duration = Duration::from_millis(500);
const MAX_TRANSIENT_BACKOFF: Duration = Duration::from_secs(30);
const MAX_TERMINAL_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct LocationSignals {
    refresh_seq: AtomicU64,
    refresh_wake: Notify,
    runtime_seq: AtomicU64,
    runtime_wake: Notify,
}

impl LocationSignals {
    pub(super) fn request_refresh(&self) {
        self.refresh_seq.fetch_add(1, Ordering::Release);
        self.refresh_wake.notify_waiters();
    }

    pub(super) fn notify_runtime_changed(&self) {
        self.runtime_seq.fetch_add(1, Ordering::Release);
        self.runtime_wake.notify_waiters();
    }

    fn refresh_seq(&self) -> u64 {
        self.refresh_seq.load(Ordering::Acquire)
    }

    fn runtime_seq(&self) -> u64 {
        self.runtime_seq.load(Ordering::Acquire)
    }

    async fn wait_refresh_after(&self, seen: u64) {
        loop {
            let notified = self.refresh_wake.notified();
            if self.refresh_seq() != seen {
                return;
            }
            notified.await;
        }
    }

    async fn wait_runtime_after(&self, seen: u64) {
        loop {
            let notified = self.runtime_wake.notified();
            if self.runtime_seq() != seen {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationPurpose {
    /// Inspect foreground access without starting a sensor or prompting.
    Permission,
    /// A low-cost reading only when already authorized.
    Coarse,
    /// The sole operation allowed to request system permission.
    Current,
}

pub struct LocationReading {
    pub permission: LocationPermission,
    pub fix: Option<LocationFix>,
}

pub trait LocationSensor: Send + Sync {
    /// Wait until the host window is interactive foreground (not unfocused
    /// split-screen or inactive). Return `false` if the host left foreground.
    fn wait_interactive(&self) -> impl Future<Output = bool> + Send {
        async { true }
    }

    /// Return None when the phone is no longer interactive or unlocked.
    fn observe(
        &self,
        purpose: LocationPurpose,
    ) -> impl Future<Output = Option<LocationReading>> + Send;
}

fn connected(status: &RuntimeStatus) -> Option<&SessionId> {
    let env = status.environment?;
    if env.application == ApplicationState::Background
        || !env.planes.control
        || env.require_delivery_connection().is_err()
    {
        return None;
    }
    Some(&status.version.as_ref()?.session_id)
}

fn interactive_foreground(status: &RuntimeStatus) -> Option<&SessionId> {
    let id = connected(status)?;
    (status.environment?.application == ApplicationState::Foreground).then_some(id)
}

fn watch_wait_ms(response_timeout: Duration) -> u64 {
    let ms = u64::try_from(response_timeout.as_millis()).unwrap_or(u64::MAX);
    let safe = if ms >= 15_000 {
        ms.saturating_sub(10_000)
    } else {
        ms.saturating_mul(2) / 3
    };
    safe.clamp(1, contract::MAX_WATCH_WAIT_MS)
}

fn error_backoff(error: RuntimeError, attempts: u32) -> Duration {
    if error == RuntimeError::Refused {
        return UNINSTALLED_BACKOFF;
    }
    let cap = match error {
        RuntimeError::PermissionDenied | RuntimeError::InvalidConfiguration => MAX_TERMINAL_BACKOFF,
        _ => MAX_TRANSIENT_BACKOFF,
    };
    let shift = attempts.min(10);
    INITIAL_ERROR_BACKOFF.saturating_mul(1u32 << shift).min(cap)
}

impl RoamieRuntime {
    /// The native runtime owner cancels this task on teardown. The inner wait
    /// also ends on transport loss, backgrounding, non-prompt inactivity, or a
    /// new session generation.
    pub async fn serve_location(
        &self,
        platform: MobilePlatform,
        sensor: impl LocationSensor,
    ) -> RuntimeResult<()> {
        let platform = match platform {
            MobilePlatform::Ios => LocationPlatform::Ios,
            MobilePlatform::Android => LocationPlatform::Android,
        };
        let mut status = self.subscribe();
        loop {
            let ready = status
                .wait_for(|s| interactive_foreground(s).is_some())
                .await?;
            let Some(id) = interactive_foreground(&ready) else {
                continue;
            };
            let session = SessionHandle {
                runtime: self.clone(),
                id: id.clone(),
            };
            let in_current = Arc::new(AtomicBool::new(false));
            let active_current = Arc::clone(&in_current);
            tokio::select! {
                biased;
                changed = status.wait_for(|s| {
                    let Some(current) = connected(s) else {
                        return true;
                    };
                    if current != id {
                        return true;
                    }
                    // Tolerate Inactive ONLY while an active Current permission sheet
                    // or post-timeout RESOLVE is executing.
                    s.environment.map(|e| e.application) != Some(ApplicationState::Foreground)
                        && !active_current.load(Ordering::Acquire)
                }) => { changed?; }
                () = session.watch_location(platform, &sensor, in_current) => {}
            }
        }
    }
}

enum PollError {
    NotInteractive,
    Runtime(RuntimeError),
}

impl From<RuntimeError> for PollError {
    fn from(error: RuntimeError) -> Self {
        Self::Runtime(error)
    }
}

struct WatchAttempt {
    advertised: LocationPermission,
    sent_coarse: bool,
    observed_at: Instant,
    refresh_seq: u64,
}

struct CurrentRequestGuard(Arc<AtomicBool>);

impl CurrentRequestGuard {
    fn enter(flag: &Arc<AtomicBool>) -> Self {
        flag.store(true, Ordering::Release);
        Self(Arc::clone(flag))
    }
}

impl Drop for CurrentRequestGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct Phone<'a, S> {
    installation: String,
    platform: LocationPlatform,
    sensor: &'a S,
    signals: Arc<LocationSignals>,
    wait_ms: u64,
    in_current: Arc<AtomicBool>,
    provider: Option<SupervisedProvider>,
    seen_runtime_seq: u64,
    refreshed: Option<Instant>,
    retry_coarse_at: Option<Instant>,
    last_refresh_seq: u64,
}

impl SessionHandle {
    async fn watch_location(
        &self,
        platform: LocationPlatform,
        sensor: &impl LocationSensor,
        in_current: Arc<AtomicBool>,
    ) {
        // Keep the pairing's random local ID private. Scope the derived ID
        // to this service. Removal and re-pairing rotate it automatically.
        let Ok((instance, signals, wait_ms)) = self
            .call(|session, resources| {
                Ok((
                    session.pairing.instance_id(),
                    Arc::clone(&session.location_signals),
                    watch_wait_ms(resources.config.response_timeout),
                ))
            })
            .await
        else {
            return;
        };
        let digest = Sha256::new()
            .chain_update(b"roamie/location/v1\0")
            .chain_update(instance)
            .finalize();
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&digest[..16]);
        let initial_runtime_seq = signals.runtime_seq();
        let mut phone = Phone {
            installation: format!("{:032x}", u128::from_be_bytes(bytes)),
            platform,
            sensor,
            signals: Arc::clone(&signals),
            wait_ms,
            in_current,
            provider: None,
            seen_runtime_seq: initial_runtime_seq,
            refreshed: None,
            retry_coarse_at: None,
            last_refresh_seq: 0,
        };
        let mut error_attempts = 0u32;
        let mut last_not_interactive: Option<Instant> = None;
        loop {
            if interactive_foreground(&self.runtime.status()) != Some(&self.id) {
                return;
            }
            if !sensor.wait_interactive().await {
                return;
            }
            if interactive_foreground(&self.runtime.status()) != Some(&self.id) {
                return;
            }
            match self
                .control_for(RequestClass::Location, |client| async {
                    Ok(phone.poll(client).await)
                })
                .await
            {
                Ok(Ok(())) => {
                    error_attempts = 0;
                    last_not_interactive = None;
                }
                Ok(Err(PollError::NotInteractive)) => {
                    // Focus dropped right before or during a native read. Park on
                    // wait_interactive() / Foreground without burning discovery RPCs.
                    if last_not_interactive
                        .is_some_and(|at| at.elapsed() < Duration::from_millis(100))
                    {
                        sleep(Duration::from_millis(250)).await;
                    }
                    last_not_interactive = Some(Instant::now());
                }
                Ok(Err(PollError::Runtime(error))) | Err(error) => {
                    last_not_interactive = None;
                    let delay = error_backoff(error, error_attempts);
                    error_attempts = error_attempts.saturating_add(1);
                    let seen_runtime = signals.runtime_seq();
                    tokio::select! {
                        biased;
                        () = signals.wait_runtime_after(seen_runtime) => {
                            error_attempts = 0;
                        }
                        () = sleep(delay) => {}
                    }
                }
            }
        }
    }
}

async fn wait_for_due_refresh(
    signals: &LocationSignals,
    seen_refresh_seq: u64,
    due_at: Option<Instant>,
) {
    signals.wait_refresh_after(seen_refresh_seq).await;
    if let Some(at) = due_at
        && Instant::now() < at
    {
        sleep_until(at).await;
    }
}

impl<S: LocationSensor> Phone<'_, S> {
    async fn require_current(
        &mut self,
        provider: &SupervisedProvider,
        client: &OMachineClient,
    ) -> Result<(), PollError> {
        let live =
            extension::connected_supervised_package(client, contract::PACKAGE, contract::INTERFACE)
                .await;
        match live {
            Ok(actual) if actual == *provider => Ok(()),
            Ok(_) => {
                self.provider = None;
                Err(PollError::Runtime(RuntimeError::Interrupted))
            }
            Err(error) => {
                self.provider = None;
                Err(PollError::Runtime(error))
            }
        }
    }

    async fn send(
        &mut self,
        provider: &SupervisedProvider,
        client: &OMachineClient,
        action: &str,
        value: impl serde::Serialize,
    ) -> Result<proto::Value, PollError> {
        let payload =
            serde_json::to_value(value).map_err(|_| PollError::Runtime(RuntimeError::Protocol))?;
        let result = client
            .control(format!("{}.{action}", provider.owner), payload)
            .await;
        self.unpack_control_result(result)
    }

    async fn prepare_watch(
        &mut self,
        provider: &SupervisedProvider,
        client: &OMachineClient,
        purpose: LocationPurpose,
        refresh_seq: u64,
    ) -> Result<(LocationWatchRequest, WatchAttempt), PollError> {
        let reading = self.read(purpose).await?;
        let observed_at = Instant::now();
        let mut watch = LocationWatchRequest {
            installation: self.installation.clone(),
            platform: self.platform,
            permission: reading.permission,
            coarse: None,
            wait_ms: Some(self.wait_ms),
        };
        if purpose == LocationPurpose::Coarse
            && reading.permission.can_sample()
            && let Some(mut coarse) = reading.fix.and_then(LocationFix::coarse)
        {
            self.require_current(provider, client).await?;
            watch.permission = self.read(LocationPurpose::Permission).await?.permission;
            let extra_ms = u64::try_from(observed_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            coarse.observed_age_ms = coarse.observed_age_ms.saturating_add(extra_ms);
            if watch.permission.can_sample() && coarse.valid() {
                watch.coarse = Some(coarse);
            }
        }
        let attempt = WatchAttempt {
            advertised: watch.permission,
            sent_coarse: watch.coarse.is_some(),
            observed_at,
            refresh_seq,
        };
        Ok((watch, attempt))
    }

    async fn ensure_provider(
        &mut self,
        client: &OMachineClient,
    ) -> Result<SupervisedProvider, PollError> {
        let runtime_seq = self.signals.runtime_seq();
        if runtime_seq != self.seen_runtime_seq {
            self.provider = None;
            self.seen_runtime_seq = runtime_seq;
        }
        if let Some(cached) = &self.provider {
            return Ok(cached.clone());
        }
        let discovered = extension::discover_supervised_provider(
            client,
            contract::PACKAGE,
            contract::INTERFACE,
            contract::ACTIONS,
        )
        .await?;
        self.provider = Some(discovered.clone());
        Ok(discovered)
    }

    async fn poll(&mut self, client: Arc<OMachineClient>) -> Result<(), PollError> {
        let provider = self.ensure_provider(&client).await?;
        let current_refresh_seq = self.signals.refresh_seq();
        let send_pending = current_refresh_seq != self.last_refresh_seq;
        let due = self
            .refreshed
            .is_none_or(|at| at.elapsed() >= REFRESH_INTERVAL);
        let in_cooldown = !send_pending
            && self
                .retry_coarse_at
                .is_some_and(|until| Instant::now() < until);
        let want_coarse = !in_cooldown && (self.refreshed.is_none() || (due && send_pending));
        let purpose = if want_coarse {
            LocationPurpose::Coarse
        } else {
            LocationPurpose::Permission
        };
        let (watch, attempt) = self
            .prepare_watch(&provider, &client, purpose, current_refresh_seq)
            .await?;
        if purpose == LocationPurpose::Coarse
            && attempt.advertised.can_sample()
            && !attempt.sent_coarse
        {
            // Cold sensor returned no fix: keep refreshed unset and retry after cooldown.
            self.retry_coarse_at = Some(Instant::now() + COARSE_RETRY_COOLDOWN);
        }
        if !attempt.sent_coarse && attempt.advertised.can_sample() {
            return self
                .watch_with_refresh_wakeup(&provider, &client, watch, attempt)
                .await;
        }
        let response = self
            .send(&provider, &client, contract::WATCH, watch)
            .await?;
        self.finish_watch(&provider, &client, response, attempt)
            .await
    }

    async fn watch_with_refresh_wakeup(
        &mut self,
        provider: &SupervisedProvider,
        client: &OMachineClient,
        watch: LocationWatchRequest,
        attempt: WatchAttempt,
    ) -> Result<(), PollError> {
        let due_at = self.refreshed.map(|at| at + REFRESH_INTERVAL);
        let signals = Arc::clone(&self.signals);
        let watch_payload =
            serde_json::to_value(&watch).map_err(|_| PollError::Runtime(RuntimeError::Protocol))?;
        let watch_op = format!("{}.{}", provider.owner, contract::WATCH);
        let mut watch_fut = std::pin::pin!(client.control(watch_op, watch_payload));
        let response = tokio::select! {
            biased;
            res = &mut watch_fut => self.unpack_control_result(res)?,
            () = wait_for_due_refresh(&signals, attempt.refresh_seq, due_at) => {
                // User send made refresh due while WATCH is idle. Sample coarse while
                // the existing WATCH remains live on the server so no locate() is dropped.
                let fresh_seq = self.signals.refresh_seq();
                let sample = tokio::select! {
                    biased;
                    res = &mut watch_fut => {
                        let payload = self.unpack_control_result(res)?;
                        return self
                            .finish_watch(provider, client, payload, attempt)
                            .await;
                    }
                    prepared = self.prepare_watch(provider, client, LocationPurpose::Coarse, fresh_seq) => prepared?,
                };
                let (next_watch, next_attempt) = sample;
                if next_attempt.advertised.can_sample() && !next_attempt.sent_coarse {
                    self.retry_coarse_at = Some(Instant::now() + COARSE_RETRY_COOLDOWN);
                }
                // Send replacement WATCH while keeping the prior watch alive until
                // the server atomically swaps waiting channels (zero availability gap).
                let replacement_op = format!("{}.{}", provider.owner, contract::WATCH);
                let replacement_payload = serde_json::to_value(&next_watch)
                    .map_err(|_| PollError::Runtime(RuntimeError::Protocol))?;
                let mut replacement_fut =
                    std::pin::pin!(client.control(replacement_op, replacement_payload));
                let mut prior_closed = false;
                let replacement = loop {
                    tokio::select! {
                        biased;
                        res = &mut replacement_fut => break self.unpack_control_result(res)?,
                        _ = &mut watch_fut, if !prior_closed => {
                            prior_closed = true;
                        }
                    }
                };
                return self
                    .finish_watch(provider, client, replacement, next_attempt)
                    .await;
            }
        };
        self.finish_watch(provider, client, response, attempt).await
    }

    fn unpack_control_result(
        &mut self,
        result: sdk::Result<proto::wire::ControlResponse>,
    ) -> Result<proto::Value, PollError> {
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                self.provider = None;
                return Err(PollError::Runtime(error.into()));
            }
        };
        if !response.ok {
            // A reload interrupts an established watch. Drop cached provider and
            // rediscover without replaying the request.
            self.provider = None;
            let mapped = extension::control_error(&response.payload);
            return Err(PollError::Runtime(match mapped {
                RuntimeError::PermissionDenied | RuntimeError::TimedOut => mapped,
                _ => RuntimeError::Interrupted,
            }));
        }
        Ok(response.payload)
    }

    async fn finish_watch(
        &mut self,
        provider: &SupervisedProvider,
        client: &OMachineClient,
        response: proto::Value,
        attempt: WatchAttempt,
    ) -> Result<(), PollError> {
        let task: LocationWatchAssignment = serde_json::from_value(response)
            .map_err(|_| PollError::Runtime(RuntimeError::Protocol))?;
        if attempt.sent_coarse {
            self.refreshed = Some(attempt.observed_at);
            self.retry_coarse_at = None;
            self.last_refresh_seq = attempt.refresh_seq;
        }
        if let Some(request) = task.request {
            if !contract::is_valid_location_id(&request)
                || attempt.advertised == LocationPermission::Denied
            {
                return Err(PollError::Runtime(RuntimeError::Protocol));
            }
            let _guard = CurrentRequestGuard::enter(&self.in_current);
            let resolve_seq = self.signals.refresh_seq();
            let resolved_fix = timeout(
                contract::FIX_TIMEOUT.saturating_sub(Duration::from_secs(1)),
                self.answer(provider, client, request, attempt.advertised),
            )
            .await
            .map_err(|_| PollError::Runtime(RuntimeError::TimedOut))??;
            if resolved_fix {
                self.refreshed = Some(Instant::now());
                self.retry_coarse_at = None;
                self.last_refresh_seq = resolve_seq;
            }
        }
        Ok(())
    }

    async fn read(&self, purpose: LocationPurpose) -> Result<LocationReading, PollError> {
        let reading = match timeout(Duration::from_secs(3), self.sensor.observe(purpose)).await {
            Ok(sample) => sample,
            // A cold sensor must not keep an authorized phone out of discovery.
            Err(_) if purpose == LocationPurpose::Coarse => timeout(
                Duration::from_secs(1),
                self.sensor.observe(LocationPurpose::Permission),
            )
            .await
            .map_err(|_| PollError::Runtime(RuntimeError::TimedOut))?,
            Err(_) => return Err(PollError::Runtime(RuntimeError::TimedOut)),
        };
        reading.ok_or(PollError::NotInteractive)
    }

    async fn answer(
        &mut self,
        provider: &SupervisedProvider,
        client: &OMachineClient,
        request: String,
        advertised: LocationPermission,
    ) -> Result<bool, PollError> {
        self.require_current(provider, client).await?;
        let started = Instant::now();
        let result = timeout(
            SENSOR_TIMEOUT,
            self.sensor.observe(LocationPurpose::Current),
        )
        .await;
        self.require_current(provider, client).await?;
        let outcome = match result {
            Ok(None) => return Err(PollError::NotInteractive),
            Err(_) => {
                // Skip observe(Permission) on SENSOR_TIMEOUT: if the permission sheet is
                // still open (iOS .inactive / Android VISIBLE), observe(Permission) would
                // return None and drop the RESOLVE(Unavailable) reply.
                LocationOutcome::Unavailable
            }
            Ok(Some(reading)) => {
                let received = Instant::now();
                let budget_ms =
                    u64::try_from(received.saturating_duration_since(started).as_millis())
                        .unwrap_or(u64::MAX);
                let current = self.read(LocationPurpose::Permission).await?.permission;
                let extra_ms = u64::try_from(received.elapsed().as_millis()).unwrap_or(u64::MAX);
                reading.outcome(advertised, current, budget_ms, extra_ms)
            }
        };
        let has_fix = matches!(
            outcome,
            LocationOutcome::Precise(_) | LocationOutcome::Approximate(_)
        );
        let resolution = LocationResolution {
            installation: self.installation.clone(),
            request,
            outcome,
        };
        self.send(provider, client, contract::RESOLVE, resolution)
            .await?;
        Ok(has_fix)
    }
}

impl LocationReading {
    fn outcome(
        self,
        advertised: LocationPermission,
        current: LocationPermission,
        budget_ms: u64,
        extra_ms: u64,
    ) -> LocationOutcome {
        if self.permission == LocationPermission::Denied || current == LocationPermission::Denied {
            return LocationOutcome::Denied;
        }
        let Some(mut fix) = self
            .fix
            .filter(|f| f.valid() && f.observed_age_ms <= budget_ms)
        else {
            return LocationOutcome::Unavailable;
        };
        fix.observed_age_ms = fix.observed_age_ms.saturating_add(extra_ms);
        if !fix.valid() || !current.can_sample() || !self.permission.can_sample() {
            return LocationOutcome::Unavailable;
        }
        if [advertised, self.permission, current].contains(&LocationPermission::Approximate) {
            return fix
                .coarse()
                .map_or(LocationOutcome::Unavailable, LocationOutcome::Approximate);
        }
        LocationOutcome::Precise(fix)
    }
}
