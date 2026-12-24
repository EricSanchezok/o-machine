// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise the mobile owner over signed loopback HTTP. The native sensor
//! cannot supply a fix until the test explicitly completes its callback.
use super::{
    faults::{Connected, Reply, with_responses},
    host,
};
use crate::harness::TestResult;
use gateway::protocol::PATH_CONTROL;
use o_machine_roamie_core::{
    contract::lifecycle::ApplicationState,
    runtime::{
        LocationFix, LocationPermission as Permission, LocationPurpose as Purpose, LocationReading,
        LocationSensor, MobilePlatform,
    },
};
use proto::wire::ControlRequest;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

type Observation = (Purpose, oneshot::Sender<Option<LocationReading>>);
struct Sensor(mpsc::UnboundedSender<Observation>);

impl LocationSensor for Sensor {
    async fn observe(&self, purpose: Purpose) -> Option<LocationReading> {
        let (reply, result) = oneshot::channel();
        self.0.send((purpose, reply)).ok()?;
        result.await.ok()?
    }
}

fn start(app: &Connected) -> mpsc::UnboundedReceiver<Observation> {
    let (sensor, events) = mpsc::unbounded_channel();
    let runtime = app.runtime.clone();
    tokio::spawn(async move {
        runtime
            .serve_location(MobilePlatform::Ios, Sensor(sensor))
            .await
    });
    events
}

fn reading(permission: Permission, with_fix: bool) -> LocationReading {
    LocationReading {
        permission,
        fix: with_fix.then(|| LocationFix {
            latitude: 31.234_567,
            longitude: 121.491_234,
            accuracy_m: 17.5,
            observed_at_ms: kernel::SystemClock::new().now_ms(),
        }),
    }
}

async fn answer(
    events: &mut mpsc::UnboundedReceiver<Observation>,
    expected: Purpose,
    permission: Permission,
    with_fix: bool,
) -> TestResult {
    let (purpose, tx) = events.recv().await.ok_or("lost sensor")?;
    assert_eq!(purpose, expected);
    tx.send(Some(reading(permission, with_fix)))
        .map_err(|_| "sensor cancelled")?;
    Ok(())
}

fn directory(package: &str, epoch: u64) -> Value {
    json!({"ok":true,"payload":{"extensions":[{
        "id":"phone","package":package,"connected":true,"epoch":epoch,
        "control_namespaces":["phone"],"interfaces":["location@1.0"],
        "permissions":{"extension_id":"phone"},
        "management":{"kind":"supervised","enabled":true,"state":"running"}
    }]}})
}

fn owner(app: &Connected) -> TestResult {
    app.next_reply(
        PATH_CONTROL,
        Reply::Control(directory("omachine/location", 1)),
    )
}

fn provider(app: &Connected) -> TestResult {
    owner(app)?;
    app.next_reply(
        PATH_CONTROL,
        Reply::Control(json!({"ok":true,"payload":{"services":[{
            "namespace":"phone","owner":"ext:phone","interface":"location@1.0",
            "actions":[{"name":"watch"},{"name":"resolve"}]
        }]}})),
    )
}

fn capture(app: &Connected, payload: &Value) -> TestResult<oneshot::Receiver<ControlRequest>> {
    let (tx, rx) = oneshot::channel();
    app.next_reply(
        PATH_CONTROL,
        Reply::CaptureControl(tx, json!({"ok":true,"payload":payload})),
    )?;
    Ok(rx)
}

#[tokio::test]
async fn no_sensor_access_for_a_lookalike_service() -> TestResult {
    with_responses(async |app| {
        let denied = app.hold_reply(
            PATH_CONTROL,
            Reply::Control(directory("unrelated/location", 1)),
        )?;
        let mut events = start(&app);
        denied.arrived.await?;
        let _ = denied.release.send(());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(250), events.recv())
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn coarse_watch_and_permission_downgrade_discard_subgrid_precision() -> TestResult {
    with_responses(async |app| {
        provider(&app)?;
        owner(&app)?;
        let watch = capture(&app, &json!({"request":"a".repeat(32)}))?;
        owner(&app)?;
        owner(&app)?;
        let resolution = capture(&app, &json!({}))?;
        let mut events = start(&app);
        answer(&mut events, Purpose::Coarse, Permission::Precise, true).await?;
        answer(&mut events, Purpose::Permission, Permission::Precise, false).await?;
        let request = watch.await?;
        assert_eq!(request.op, "phone.watch");
        assert_eq!(request.payload["coarse"]["latitude_e2"], 3123);
        assert!(request.payload["coarse"].get("latitude").is_none());
        assert_ne!(
            request.payload["installation"],
            app.session.pairing_instance_id().await?
        );
        answer(&mut events, Purpose::Current, Permission::Precise, true).await?;
        answer(
            &mut events,
            Purpose::Permission,
            Permission::Approximate,
            false,
        )
        .await?;
        let reply = resolution.await?;
        assert_eq!(reply.op, "phone.resolve");
        assert_eq!(
            reply.payload["installation"],
            request.payload["installation"]
        );
        assert_eq!(reply.payload["request"], "a".repeat(32));
        assert_eq!(reply.payload["outcome"]["kind"], "approximate");
        assert_eq!(reply.payload["outcome"]["fix"]["latitude_e2"], 3123);
        assert!(reply.payload["outcome"]["fix"].get("latitude").is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn background_drops_the_in_flight_native_request() -> TestResult {
    with_responses(async |app| {
        provider(&app)?;
        let watch = capture(&app, &json!({"request":"b".repeat(32)}))?;
        owner(&app)?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        assert!(watch.await?.payload.get("coarse").is_none());
        let (purpose, mut pending) = events.recv().await.ok_or("missing location request")?;
        assert_eq!(purpose, Purpose::Current);
        let mut state = host();
        state.application = ApplicationState::Background;
        app.runtime.update_host(state).await?;
        pending.closed().await;
        assert!(
            pending
                .send(Some(reading(Permission::Precise, true)))
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn switching_pairings_drops_the_native_result_even_on_the_same_machine() -> TestResult {
    with_responses(async |app| {
        let second = super::enroll(
            &app.runtime,
            &app.admin,
            sdk::CreatePairingRequest::full(None),
        )
        .await?;
        provider(&app)?;
        let watch = capture(&app, &json!({"request":"c".repeat(32)}))?;
        owner(&app)?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        let _ = watch.await?;
        let (purpose, mut pending) = events.recv().await.ok_or("missing location request")?;
        assert_eq!(purpose, Purpose::Current);
        let next = app.runtime.activate(&second).await?;
        assert_ne!(next.id(), app.session.id());
        pending.closed().await;
        assert!(
            pending
                .send(Some(reading(Permission::Precise, true)))
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn replaced_provider_cannot_trigger_a_permission_prompt() -> TestResult {
    with_responses(async |app| {
        provider(&app)?;
        let watch = capture(&app, &json!({"request":"d".repeat(32)}))?;
        let recheck = app.hold_reply(
            PATH_CONTROL,
            Reply::Control(directory("omachine/location", 2)),
        )?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        let _ = watch.await?;
        recheck.arrived.await?;
        let _ = recheck.release.send(());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(250), events.recv())
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

pub(super) async fn hold_watch(app: &Connected) -> TestResult<oneshot::Sender<()>> {
    provider(app)?;
    let watch = app.hold_reply(PATH_CONTROL, Reply::Forward)?;
    let mut events = start(app);
    answer(
        &mut events,
        Purpose::Coarse,
        Permission::Undetermined,
        false,
    )
    .await?;
    watch.arrived.await?;
    Ok(watch.release)
}

#[tokio::test]
async fn interrupted_watch_rediscovers_without_leaving_the_foreground() -> TestResult {
    with_responses(async |app| {
        provider(&app)?;
        app.next_reply(PATH_CONTROL, Reply::Control(json!({"ok":false})))?;
        provider(&app)?;
        let next = capture(&app, &json!({"request":null}))?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        assert_eq!(next.await?.op, "phone.watch");
        Ok(())
    })
    .await
}
