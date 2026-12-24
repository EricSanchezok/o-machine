// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Optional native callbacks. No positions, prompts or settings cross the JS bridge.
use super::{RoamieRuntimeHandle, execute};
use crate::{
    BridgeError,
    types::{LocationPermission, LocationPurpose, MobilePlatform},
};
use o_machine_roamie_core::runtime;

#[derive(uniffi::Record)]
pub struct LocationFix {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy_m: f64,
    pub observed_at_ms: i64,
}

#[derive(uniffi::Record)]
pub struct LocationReading {
    pub permission: LocationPermission,
    pub fix: Option<LocationFix>,
}

#[uniffi::export(callback_interface)]
#[async_trait::async_trait]
pub trait LocationSensor: Send + Sync {
    async fn observe(&self, purpose: LocationPurpose) -> Option<LocationReading>;
}

struct Sensor(Box<dyn LocationSensor>);

impl runtime::LocationSensor for Sensor {
    async fn observe(&self, purpose: runtime::LocationPurpose) -> Option<runtime::LocationReading> {
        let reading = self.0.observe(purpose.into()).await?;
        Some(runtime::LocationReading {
            permission: reading.permission.into(),
            fix: reading.fix.map(|fix| runtime::LocationFix {
                latitude: fix.latitude,
                longitude: fix.longitude,
                accuracy_m: fix.accuracy_m,
                observed_at_ms: fix.observed_at_ms,
            }),
        })
    }
}

#[uniffi::export]
impl RoamieRuntimeHandle {
    pub async fn serve_location(
        &self,
        platform: MobilePlatform,
        sensor: Box<dyn LocationSensor>,
    ) -> Result<(), BridgeError> {
        let runtime = self.runtime.clone();
        execute(async move {
            runtime
                .serve_location(platform.into(), Sensor(sensor))
                .await
        })
        .await
    }
}
